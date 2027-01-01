//! Generated service configs under `<data>/config/`. Every service binds 127.0.0.1 only (D20),
//! and rendering is pure: the same inputs give the same bytes on every OS. Paths are written
//! through `ConfigPath`, which validates and escapes them.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::catalog::schema::RuntimeVersion;
use crate::error::{Error, Result, escape_untrusted};
use crate::install::InstalledRuntime;
use crate::layout;
use crate::paths::Paths;
use crate::php_manifest;
use crate::php_settings::{self, ErrorReporting, PhpIni, PhpSettings, PmMode};
use crate::ports;
pub(crate) use crate::proc_run::{run_bounded_with_input, run_bounded_within};
use crate::service::spec::ServiceId;
use crate::service_settings::{
    self, MysqlSettings, NginxSettings, PostgresqlSettings, Service, invalid_store,
};
use crate::site::{Rewrite, Site};
use crate::supervisor::registry;
use crate::version::PatchVersion;

/// Generates every service config for the installed runtimes and the user's sites.
///
/// Returns notes for the supervisor's log about extensions or `sendmail_path` left out.
///
/// Errors: a bad settings store refuses before any file is written. A line with no fixed
/// FPM port is an error, never another port (D15, D20).
pub fn generate(
    paths: &Paths,
    installed: &[InstalledRuntime],
    sites: &[Site],
) -> Result<Vec<String>> {
    let mut php = php_lines_configured(paths, installed)?;
    let mut notes: Vec<String> = php
        .iter()
        .flat_map(|line| {
            line.extensions
                .notes
                .iter()
                .map(|note| format!("PHP {} ({}): {note}", line.line, line.version))
        })
        .collect();
    let mailpit = registry::selected(paths, installed, "mailpit")?.filter(|_| cfg!(unix));
    if let Some(mailpit) = mailpit {
        let program = mailpit_program(&paths.runtime_dir(&mailpit.name, &mailpit.version));
        match sendmail_command(&program, ports::MAIL_SMTP) {
            Ok(command) => {
                for line in &mut php {
                    line.sendmail = Some(command.clone());
                }
            }
            Err(note) => notes.push(note),
        }
    }
    let services = service_stores(paths)?;
    let secret = phpmyadmin_secret(paths)?;
    let missing = unready_sites(paths, sites);
    let postgresql_password = postgresql_password(paths, installed, &services.postgresql)?;
    let tools = web_tools(paths, installed, &php, postgresql_password)?;
    let mut files = render(paths, &php, &services, &secret, &tools, sites, &missing)?;
    if registry::selected(paths, installed, "valkey")?.is_some() {
        files.push((
            valkey_conf_path(paths),
            render_valkey(paths, ports::VALKEY)?,
        ));
    }
    if cfg!(unix) && registry::selected(paths, installed, "postgresql")?.is_some() {
        files.push((
            postgresql_conf_path(paths),
            render_postgresql(paths, ports::POSTGRESQL)?,
        ));
        files.push((
            postgresql_hba_path(paths),
            render_postgresql_hba(postgresql_password),
        ));
    }
    // A folder that already exists is checked, never repaired.
    for (path, _) in &files {
        layout::ensure_private_dir(path.parent().expect("a file path has a parent"))?;
    }
    // The generated config names phpMyAdmin's TempDir, so it is created privately too.
    layout::ensure_private_dir(&phpmyadmin_web_dir(paths))?;
    layout::ensure_private_dir(&phpmyadmin_tmp_dir(paths))?;
    // Adminer keeps its sessions and failed-login counter here, never in a shared /tmp.
    if tools.adminer.is_some() {
        layout::ensure_private_dir(&adminer_web_dir(paths))?;
        layout::ensure_private_dir(&adminer_sessions_dir(paths))?;
        layout::ensure_private_dir(&adminer_tmp_dir(paths))?;
    }
    // Nginx refuses the whole config if a log folder is missing, so make it before the file
    // that names it. Logs are rotated only at this start.
    layout::ensure_private_dir(&paths.logs_dir())?;
    layout::ensure_private_dir(&paths.site_logs_dir())?;
    for site in sites {
        layout::rotate_if_full(&paths.site_access_log(&site.slug));
        layout::rotate_if_full(&paths.site_error_log(&site.slug));
    }
    for (path, contents) in &files {
        layout::write_atomic(path, contents.as_bytes())?;
    }
    Ok(notes)
}

/// A rendered `nginx.conf`, and where it holds the sites' custom rules.
pub(crate) struct NginxConf {
    pub(crate) text: String,
    /// A site's slug and the 1-based lines of its custom rules, once per server block.
    pub(crate) custom_rules: Vec<(String, Range<usize>)>,
}

/// The `nginx.conf` [`generate`] would write, without writing it. Reads only.
pub(crate) fn render_nginx_marked(
    paths: &Paths,
    installed: &[InstalledRuntime],
    sites: &[Site],
) -> Result<NginxConf> {
    let php = php_lines_configured(paths, installed)?;
    let postgresql_password =
        postgresql_password(paths, installed, &service_settings::load_postgresql(paths)?)?;
    let tools = web_tools(paths, installed, &php, postgresql_password)?;
    render_nginx_parts(
        paths,
        &php,
        &service_settings::load_nginx(paths)?,
        &tools,
        sites,
        &unready_sites(paths, sites),
    )
}

/// Writes a rendered `nginx.conf` over the live one, atomically, and no
/// other file.
pub fn write_nginx_conf(paths: &Paths, contents: &str) -> Result<()> {
    layout::ensure_private_dir(&paths.config_dir())?;
    layout::write_atomic(&nginx_conf_path(paths), contents.as_bytes())
}

/// The slugs of the sites that answer 503. Folders are checked here because
/// [`render_nginx`] only builds strings.
fn unready_sites<'a>(paths: &Paths, sites: &'a [Site]) -> Vec<&'a str> {
    sites
        .iter()
        .filter(|site| !site.folders_ready(paths))
        .map(|site| site.slug.as_str())
        .collect()
}

/// The web tools Nginx serves, beside the sites.
#[derive(Debug, Default)]
pub(crate) struct WebTools {
    /// The selected phpMyAdmin's folder, when one is installed.
    pub(crate) phpmyadmin: Option<PathBuf>,
    /// Adminer, when it is installed and can run.
    pub(crate) adminer: Option<AdminerServe>,
}

/// How Nginx and PHP-FPM serve Adminer (`build/adminer/README.md`).
#[derive(Debug)]
pub(crate) struct AdminerServe {
    /// The selected Adminer's folder: CK Dev's `index.php` entry and
    /// upstream's `adminer/`.
    pub(crate) root: PathBuf,
    /// The PHP line whose FPM master runs Adminer's pool.
    pub(crate) line: String,
    /// The pool's private socket ([`adminer_socket`]).
    pub(crate) socket: PathBuf,
    /// Whether PostgreSQL asks for its password on 127.0.0.1, while
    /// PostgreSQL is installed; `None` offers no PostgreSQL.
    pub(crate) postgresql: Option<bool>,
    /// Whether Valkey is installed, so Redis is offered.
    pub(crate) redis: bool,
}

/// Adminer is served only on Unix, on the newest PHP 8.0+ line, and only while its socket
/// path fits.
pub(crate) fn web_tools(
    paths: &Paths,
    installed: &[InstalledRuntime],
    php: &[PhpLine],
    postgresql_password: bool,
) -> Result<WebTools> {
    let phpmyadmin = registry::selected(paths, installed, "phpmyadmin")?
        .map(|selected| paths.runtime_dir(&selected.name, &selected.version));
    let mut adminer = None;
    if cfg!(unix)
        && let Some(selected) = registry::selected(paths, installed, "adminer")?
        && let Some(line) = crate::adminer::php_line(php)
        && let Some(socket) = adminer_socket(paths)?
    {
        adminer = Some(AdminerServe {
            root: paths.runtime_dir(&selected.name, &selected.version),
            line: line.line.clone(),
            socket,
            postgresql: registry::selected(paths, installed, "postgresql")?
                .map(|_| postgresql_password),
            redis: registry::selected(paths, installed, "valkey")?.is_some(),
        });
    }
    Ok(WebTools {
        phpmyadmin,
        adminer,
    })
}

/// One installed PHP line: its selected patch and folder. The service registry reads the
/// same list, so configs and services agree.
pub(crate) struct PhpLine {
    /// The minor line, as the port map and the file names spell it ("8.5").
    pub(crate) line: String,
    pub(crate) version: RuntimeVersion,
    /// `<data>/runtimes/php/<version>`.
    pub(crate) root: PathBuf,
    /// The user's settings for the line; nothing set from [`php_lines`].
    pub(crate) settings: PhpSettings,
    /// Empty from [`php_lines`]; read before rendering so that [`render`] stays pure.
    pub(crate) extensions: php_manifest::Extensions,
    /// The `sendmail_path` command while Mailpit is installed; [`generate`] sets it.
    pub(crate) sendmail: Option<String>,
}

/// [`php_lines`] with stored settings and extensions. Reads only, so the preflight can fail
/// on a bad store before anything stops.
pub(crate) fn php_lines_configured(
    paths: &Paths,
    installed: &[InstalledRuntime],
) -> Result<Vec<PhpLine>> {
    let mut php = php_lines(paths, installed)?;
    let mut store = php_settings::load(paths)?;
    let store_path = php_settings::store_path(paths);
    for line in &mut php {
        line.settings = store.remove(&line.line).unwrap_or_default();
        line.extensions =
            php_manifest::extensions(&line.root, &line.settings.extensions).map_err(|invalid| {
                invalid_store(
                    &store_path,
                    format!("PHP {} ({}): {invalid}", line.line, line.version),
                )
            })?;
    }
    Ok(php)
}

/// The Nginx, MySQL and PostgreSQL settings stores, as one start renders
/// them.
#[derive(Debug, Clone, Default)]
pub(crate) struct ServiceStores {
    pub(crate) nginx: NginxSettings,
    pub(crate) mysql: MysqlSettings,
    pub(crate) postgresql: PostgresqlSettings,
}

/// Reads and checks the service settings stores. Reads only, so the preflight can fail
/// before anything stops.
pub(crate) fn service_stores(paths: &Paths) -> Result<ServiceStores> {
    Ok(ServiceStores {
        nginx: service_settings::load_nginx(paths)?,
        mysql: service_settings::load_mysql(paths)?,
        postgresql: service_settings::load_postgresql(paths)?,
    })
}

/// The installed PHP lines, sorted, each at its selected or newest patch. Versions not in
/// the build shape (D24) are skipped.
pub(crate) fn php_lines(paths: &Paths, installed: &[InstalledRuntime]) -> Result<Vec<PhpLine>> {
    let mut newest: BTreeMap<(u32, u32), (PatchVersion, RuntimeVersion, PathBuf)> = BTreeMap::new();
    for runtime in installed {
        if runtime.name.as_str() != "php" {
            continue;
        }
        let Some(parsed) = PatchVersion::parse(runtime.version.as_str()) else {
            continue;
        };
        let key = parsed.major_minor();
        let kept = newest.get(&key).map(|(rank, ..)| rank);
        if kept.is_none_or(|kept| &parsed > kept) {
            newest.insert(
                key,
                (
                    parsed,
                    runtime.version.clone(),
                    paths.runtime_dir(&runtime.name, &runtime.version),
                ),
            );
        }
    }
    let mut php: Vec<PhpLine> = newest
        .into_iter()
        .map(|((major, minor), (_, version, root))| PhpLine {
            line: format!("{major}.{minor}"),
            version,
            root,
            settings: PhpSettings::default(),
            extensions: php_manifest::Extensions::default(),
            sendmail: None,
        })
        .collect();
    for line in &mut php {
        check_php_port(&line.line)?;
        if cfg!(unix) {
            apply_php_selection(paths, installed, line)?;
        }
    }
    Ok(php)
}

fn apply_php_selection(
    paths: &Paths,
    installed: &[InstalledRuntime],
    line: &mut PhpLine,
) -> Result<()> {
    let path = php_selection_path(paths, &line.line);
    let Some(selected) = read_selection(&path)? else {
        return Ok(());
    };
    let runtime = installed
        .iter()
        .find(|runtime| runtime.name.as_str() == "php" && runtime.version == selected);
    let Some(runtime) = runtime.filter(|_| {
        PatchVersion::parse(selected.as_str()).is_some_and(|version| version.line() == line.line)
    }) else {
        return Err(Error::Internal(format!(
            "{} does not select an installed patch of PHP {}",
            path.display(),
            line.line
        )));
    };
    line.version = runtime.version.clone();
    line.root = paths.runtime_dir(&runtime.name, &runtime.version);
    Ok(())
}

pub(crate) fn read_selection(path: &Path) -> Result<Option<RuntimeVersion>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || metadata.len() > 128 => {
            return Err(Error::Internal(format!(
                "{} is not a runtime selection file",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("inspect", path, e)),
    }
    let selected = match fs::read_to_string(path) {
        Ok(selected) => selected,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    RuntimeVersion::new(selected.strip_suffix('\n').unwrap_or(&selected))
        .map(Some)
        .map_err(|_| Error::Internal(format!("{} has no valid runtime version", path.display())))
}

pub(crate) fn php_selection_path(paths: &Paths, line: &str) -> PathBuf {
    paths.state_dir().join(format!("php-{line}.active"))
}

pub(crate) fn check_php_port(line: &str) -> Result<()> {
    if ports::php_fpm(line).is_none() {
        return Err(Error::Internal(format!(
            "PHP {line} has no fixed PHP-FPM port; ports are never assigned silently (D15)"
        )));
    }
    Ok(())
}

/// Every generated file as (path, contents), in write order, except `valkey.conf`. Pure.
fn render(
    paths: &Paths,
    php: &[PhpLine],
    services: &ServiceStores,
    secret: &[u8; 32],
    tools: &WebTools,
    sites: &[Site],
    missing: &[&str],
) -> Result<Vec<(PathBuf, String)>> {
    let mut files = Vec::new();
    for line in php {
        files.push((
            php_ini_path(paths, &line.line),
            render_php_ini(paths, line)?,
        ));
        let adminer = tools
            .adminer
            .as_ref()
            .filter(|adminer| adminer.line == line.line);
        files.push((
            php_fpm_conf_path(paths, &line.line),
            render_php_fpm(paths, line, adminer)?,
        ));
    }
    files.push((
        nginx_conf_path(paths),
        render_nginx(paths, php, &services.nginx, tools, sites, missing)?,
    ));
    files.push((mysql_cnf_path(paths), render_mysql(paths, &services.mysql)?));
    files.push((
        phpmyadmin_config_path(paths),
        render_phpmyadmin(paths, secret)?,
    ));
    Ok(files)
}

/// `<data>/config/php-<line>.ini`: the line's ini. The PHP-FPM adapter
/// starts the line's service with `-c` on this file (D24).
pub(crate) fn php_ini_path(paths: &Paths, line: &str) -> PathBuf {
    paths.config_dir().join(format!("php-{line}.ini"))
}

/// `<data>/config/php-fpm.d/<line>.conf`: the line's FPM pool. The PHP-FPM
/// adapter starts the line's service with `-y` on this file (D24).
pub(crate) fn php_fpm_conf_path(paths: &Paths, line: &str) -> PathBuf {
    paths
        .config_dir()
        .join("php-fpm.d")
        .join(format!("{line}.conf"))
}

/// `<data>/config/nginx.conf`: the config the Nginx adapter starts with (`-c`).
pub fn nginx_conf_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("nginx.conf")
}

/// `<data>/config/mysql.cnf`: the defaults file `mysqld` starts with and
/// `mysqladmin`, its stop helper, shuts it down through.
pub(crate) fn mysql_cnf_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("mysql.cnf")
}

/// `<data>/config/phpmyadmin/config.inc.php`: phpMyAdmin's config, which
/// our phpMyAdmin build reads from the `CK_PMA_CONFIG` FastCGI parameter.
pub(crate) fn phpmyadmin_config_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("phpmyadmin").join("config.inc.php")
}

/// `<root>/bin/php` of the PHP runtime at `root`: the command-line PHP.
pub(crate) fn php_program(root: &Path) -> PathBuf {
    root.join("bin").join("php")
}

/// `<data>/config/valkey.conf`: the file `valkey-server` starts with.
pub(crate) fn valkey_conf_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("valkey.conf")
}

/// `<data>/config/postgresql.conf`: the file `postgres` starts with
/// (`-c config_file=`).
pub(crate) fn postgresql_conf_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("postgresql.conf")
}

/// `<data>/config/pg_hba.conf`: PostgreSQL's logins (`hba_file`).
pub(crate) fn postgresql_hba_path(paths: &Paths) -> PathBuf {
    paths.config_dir().join("pg_hba.conf")
}

/// `<data>/config/site-commands`: the sites' start-up scripts.
#[cfg(unix)]
pub(crate) fn site_commands_dir(paths: &Paths) -> PathBuf {
    paths.config_dir().join("site-commands")
}

/// `<data>/config/site-commands/<id>.sh`: the file `/bin/sh` runs for the
/// start-up command `id`.
#[cfg(unix)]
pub(crate) fn site_command_path(paths: &Paths, id: &ServiceId) -> PathBuf {
    site_commands_dir(paths).join(format!("{id}.sh"))
}

/// Writes one start-up script, private (0600), as the user wrote it: never interpolated
/// or logged.
#[cfg(unix)]
pub(crate) fn write_site_command(paths: &Paths, id: &ServiceId, script: &str) -> Result<PathBuf> {
    layout::ensure_private_dir(&site_commands_dir(paths))?;
    let path = site_command_path(paths, id);
    layout::write_atomic(&path, script.as_bytes())?;
    Ok(path)
}

/// Removes every start-up script but `keep`'s. Only `*.sh` entries are touched, and a link
/// is never followed. Returns what could not be removed.
#[cfg(unix)]
pub(crate) fn prune_site_commands(paths: &Paths, keep: &[ServiceId]) -> Vec<String> {
    let dir = site_commands_dir(paths);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![Error::io("read", &dir, e).to_string()],
    };
    let mut problems = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".sh")) else {
            continue;
        };
        if keep.iter().any(|id| id.as_str() == stem) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = fs::remove_file(&path) {
            problems.push(Error::io("remove", &path, e).to_string());
        }
    }
    problems
}

/// `<root>/bin/mailpit` of the Mailpit runtime at `root`: the program the
/// adapter runs and the one `sendmail_path` names.
pub(crate) fn mailpit_program(root: &Path) -> PathBuf {
    root.join("bin").join("mailpit")
}

/// Marks that MySQL's one-time initialization completed. Uninstall never removes it,
/// because it never removes the databases.
pub(crate) fn mysql_initialized_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("mysql.initialized")
}

/// One-time MySQL initialization: `--initialize-insecure`, then a bootstrap run that creates
/// `root@127.0.0.1` with no password, since apps connect over TCP (D15).
///
/// The datadir alone cannot show the second step ran, so [`mysql_initialized_path`] is the
/// gate. Data without the marker is never built over or run. A failure rolls back the
/// datadir this call built.
pub(crate) fn ensure_mysql_initialized(
    paths: &Paths,
    mysql: Option<&InstalledRuntime>,
) -> Result<()> {
    use std::process::Stdio;

    let Some(mysql) = mysql else {
        return Ok(());
    };
    let datadir = paths.mysql_data_dir();
    match mysql_init(paths)? {
        DataInit::Done => return Ok(()),
        DataInit::Build { stale_marker } => {
            // An empty datadir means the owner removed the databases, so it is ours to build.
            if stale_marker {
                let marker = mysql_initialized_path(paths);
                fs::remove_file(&marker).map_err(|e| Error::io("remove", &marker, e))?;
            }
            if !datadir.exists() {
                layout::create_private_dir(&datadir)?;
            }
            // The datadir built here gives root@127.0.0.1 no password.
            crate::mysql_auth::forget(paths)?;
        }
        // Data CK Dev never finished initializing: never touched, never run.
        DataInit::Foreign => {
            return Err(Error::Internal(format!(
                "the MySQL datadir {} holds data that CK Dev never finished initializing; \
                 inspect it, or remove the folder to rebuild it",
                datadir.display()
            )));
        }
    }
    let root = paths.runtime_dir(&mysql.name, &mysql.version);
    let server = |arg: &str| {
        let mut command = Command::new(root.join("bin").join("mysqld"));
        command.arg(format!(
            "--defaults-file={}",
            mysql_cnf_path(paths).display()
        ));
        if !arg.is_empty() {
            command.arg(arg);
        }
        command
    };
    let output = run_bounded(
        server("--initialize-insecure"),
        "run the MySQL initialization",
        &root,
    )?;
    if !output.status.success() {
        return Err(mysql_init_error(&output.stderr));
    }

    // The server is this function's own child, so a failed step ends it.
    let socket = paths.run_dir().join("mysql.sock");
    // Readiness is "the socket exists", so a stale socket from a crash goes first.
    let _ = fs::remove_file(&socket);
    let mut child = server("")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io("start the MySQL bootstrap server", &root, e))?;
    let result = bootstrap_loopback_root(paths, &root, &socket, &mut child);
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        // Roll back so a later start rebuilds the datadir whole.
        if let Err(rollback) = rollback_datadir(&datadir) {
            return Err(Error::Internal(format!(
                "{error}; and rolling the datadir back failed: {rollback}"
            )));
        }
        return Err(error);
    }
    let marker = mysql_initialized_path(paths);
    fs::write(&marker, b"initialized\n").map_err(|e| Error::io("write", &marker, e))?;
    Ok(())
}

/// What a one-time database initialization owes this profile. Only the marker records
/// completion.
enum DataInit {
    /// Fully built: the marker exists and the folder holds the databases.
    Done,
    /// No marker (or a stale one) and a missing or empty folder.
    Build { stale_marker: bool },
    /// Data without a completed initialization: never built over, never run.
    Foreign,
}

/// True when `datadir` exists and holds anything.
fn holds_data(datadir: &Path) -> Result<bool> {
    match fs::read_dir(datadir) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io("read", datadir, e)),
    }
}

fn data_init(datadir: &Path, marker: &Path) -> Result<DataInit> {
    let non_empty = holds_data(datadir)?;
    if marker.exists() {
        if non_empty {
            return Ok(DataInit::Done);
        }
        return Ok(DataInit::Build { stale_marker: true });
    }
    Ok(if non_empty {
        DataInit::Foreign
    } else {
        DataInit::Build {
            stale_marker: false,
        }
    })
}

fn mysql_init(paths: &Paths) -> Result<DataInit> {
    data_init(&paths.mysql_data_dir(), &mysql_initialized_path(paths))
}

/// True when a start may first run MySQL initialization, so the client waits longer.
pub(crate) fn mysql_init_pending(paths: &Paths) -> bool {
    matches!(mysql_init(paths), Ok(DataInit::Build { .. }))
}

/// Removes the half-built datadir and leaves the empty folder.
fn rollback_datadir(datadir: &Path) -> Result<()> {
    fs::remove_dir_all(datadir).map_err(|e| Error::io("remove", datadir, e))?;
    layout::create_private_dir(datadir)
}

/// `server` is running when called and must be gone on return.
fn bootstrap_loopback_root(
    paths: &Paths,
    root: &Path,
    socket: &Path,
    server: &mut std::process::Child,
) -> Result<()> {
    use std::time::Instant;

    let deadline = Instant::now() + BOOTSTRAP_TIMEOUT;
    loop {
        // An early child exit is the error; the log says why (port in use, bad datadir).
        if server
            .try_wait()
            .map_err(|e| Error::io("inspect", root, e))?
            .is_some()
        {
            return Err(Error::Internal(format!(
                "the MySQL bootstrap server exited early: {}",
                mysql_log_tail(paths)
            )));
        }
        if socket.exists() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(Error::Internal(format!(
                "the MySQL bootstrap server never created {}: {}",
                socket.display(),
                mysql_log_tail(paths)
            )));
        }
        std::thread::sleep(BOOTSTRAP_POLL);
    }

    // The only host a TCP connection can come from (D20). A new socket may refuse briefly,
    // so one failed attempt is retried.
    let grant = "CREATE USER IF NOT EXISTS 'root'@'127.0.0.1' IDENTIFIED BY ''; \
                 GRANT ALL PRIVILEGES ON *.* TO 'root'@'127.0.0.1' WITH GRANT OPTION;";
    let mut last_error = None;
    for attempt in 0..5 {
        let mut client = Command::new(root.join("bin").join("mysql"));
        client
            .arg(format!(
                "--defaults-file={}",
                mysql_cnf_path(paths).display()
            ))
            .arg("-u")
            .arg("root")
            .arg("-e")
            .arg(grant);
        let output = run_bounded(client, "run the MySQL grant", root)?;
        if output.status.success() {
            last_error = None;
            break;
        }
        last_error = Some(mysql_init_error(&output.stderr));
        if attempt == 4 {
            break;
        }
        std::thread::sleep(BOOTSTRAP_POLL);
    }
    if let Some(error) = last_error {
        return Err(error);
    }

    // The manager's stop contract: the [client] socket, root, no password.
    let mut shutdown = Command::new(root.join("bin").join("mysqladmin"));
    shutdown
        .arg(format!(
            "--defaults-file={}",
            mysql_cnf_path(paths).display()
        ))
        .arg("-u")
        .arg("root")
        .arg("shutdown");
    let output = run_bounded(shutdown, "run the MySQL bootstrap shutdown", root)?;
    if !output.status.success() {
        return Err(mysql_init_error(&output.stderr));
    }
    let deadline = Instant::now() + BOOTSTRAP_TIMEOUT;
    loop {
        match server.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) if Instant::now() >= deadline => {
                return Err(Error::Internal(format!(
                    "the MySQL bootstrap server never stopped: {}",
                    mysql_log_tail(paths)
                )));
            }
            Ok(None) => std::thread::sleep(BOOTSTRAP_POLL),
            Err(e) => return Err(Error::io("inspect", root, e)),
        }
    }
}

/// Runs `command`, killing it after [`BOOTSTRAP_TIMEOUT`].
fn run_bounded(command: Command, what: &'static str, root: &Path) -> Result<std::process::Output> {
    run_bounded_within(command, what, root, BOOTSTRAP_TIMEOUT)
}

/// Time limit for one bootstrap step.
const BOOTSTRAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const BOOTSTRAP_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// The initialization error a mysqld or client run reports: the last line
/// of what it printed, untrusted text escaped.
fn mysql_init_error(stderr: &[u8]) -> Error {
    let tail = String::from_utf8_lossy(stderr);
    let last = tail.lines().last().unwrap_or("(no output)");
    Error::Internal(format!(
        "MySQL initialization failed: {}",
        escape_untrusted(last)
    ))
}

/// The last lines of the generated mysql service log, for a bootstrap
/// failure that only the server's own log explains.
fn mysql_log_tail(paths: &Paths) -> String {
    let id = ServiceId::new("mysql").expect("\"mysql\" is a valid service id");
    let path = paths.service_log(&id);
    match fs::read_to_string(&path) {
        Ok(log) => {
            let mut lines: Vec<&str> = log.lines().rev().take(4).collect();
            lines.reverse();
            escape_untrusted(&lines.join("; "))
        }
        Err(_) => "(no log)".to_owned(),
    }
}

/// Marks that one major's PostgreSQL initialization completed. Uninstall never removes it.
pub(crate) fn postgresql_initialized_path(paths: &Paths, major: &str) -> PathBuf {
    paths
        .state_dir()
        .join(format!("postgresql-{major}.initialized"))
}

/// Whether 127.0.0.1 asks for a password: the stored flag counts only for the selected
/// major once its cluster is built.
pub(crate) fn postgresql_password(
    paths: &Paths,
    installed: &[InstalledRuntime],
    settings: &PostgresqlSettings,
) -> Result<bool> {
    if !settings.password {
        return Ok(false);
    }
    let Some(postgresql) = registry::selected(paths, installed, "postgresql")? else {
        return Ok(false);
    };
    let major = postgresql_major(postgresql)?;
    if !settings.password_for(&major) {
        return Ok(false);
    }
    Ok(matches!(
        data_init(
            &paths.postgresql_data_dir(&major),
            &postgresql_initialized_path(paths, &major)
        )?,
        DataInit::Done
    ))
}

/// The major of an installed PostgreSQL ("18" for `18.7-20261230-01`):
/// its data folder's name, as each major needs its own.
pub(crate) fn postgresql_major(runtime: &InstalledRuntime) -> Result<String> {
    PatchVersion::parse_runtime("postgresql", runtime.version.as_str())
        .map(|version| crate::version::line_of("postgresql", &version))
        .ok_or_else(|| {
            Error::Internal(format!(
                "postgresql {} is not a PostgreSQL version",
                runtime.version
            ))
        })
}

/// One-time PostgreSQL initialization, with the same states as MySQL's ([`DataInit`]).
///
/// `initdb` builds into a staging folder, then the marker is written and the folder renamed
/// into place, so a crash leaves nothing that reads as done. Foreign data is never built
/// over. A new cluster clears its major's password choice.
pub(crate) fn ensure_postgresql_initialized(
    paths: &Paths,
    postgresql: Option<&InstalledRuntime>,
) -> Result<()> {
    let Some(postgresql) = postgresql else {
        return Ok(());
    };
    let major = postgresql_major(postgresql)?;
    let datadir = paths.postgresql_data_dir(&major);
    let marker = postgresql_initialized_path(paths, &major);
    refuse_linked_dir(&datadir)?;
    match data_init(&datadir, &marker)? {
        DataInit::Done => return Ok(()),
        DataInit::Build { stale_marker } => {
            if stale_marker {
                fs::remove_file(&marker).map_err(|e| Error::io("remove", &marker, e))?;
            }
        }
        DataInit::Foreign => return Err(postgresql_foreign(&datadir)),
    }
    // The new cluster has no password, so clear its flag. Other majors keep theirs.
    if service_settings::load_postgresql(paths)?.password_for(&major) {
        service_settings::save_postgresql(paths, PostgresqlSettings::default())?;
    }
    layout::ensure_private_dir(&paths.postgresql_dir())?;
    let staging = paths.postgresql_dir().join(format!(".{major}.initdb"));
    remove_tree_if_present(&staging)?;
    let root = paths.runtime_dir(&postgresql.name, &postgresql.version);
    let mut initdb = Command::new(root.join("bin").join("initdb"));
    initdb
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg("-D")
        .arg(&staging)
        .args([
            "-U",
            "postgres",
            "--auth=trust",
            "-E",
            "UTF8",
            "--locale-provider=builtin",
            "--builtin-locale=C.UTF-8",
            "--locale=C",
            "--no-instructions",
        ]);
    let output = run_bounded_within(
        initdb,
        "run the PostgreSQL initialization",
        &root,
        INITDB_TIMEOUT,
    )?;
    if !output.status.success() {
        let _ = remove_tree_if_present(&staging);
        let tail = String::from_utf8_lossy(&output.stderr);
        let last = tail.lines().last().unwrap_or("(no output)");
        return Err(Error::Internal(format!(
            "PostgreSQL initialization failed: {}",
            escape_untrusted(last)
        )));
    }
    // Data that appeared while initdb ran is someone else's: write no marker.
    if holds_data(&datadir)? {
        remove_tree_if_present(&staging)?;
        return Err(postgresql_foreign(&datadir));
    }
    layout::write_atomic(&marker, b"initialized\n")?;
    // An empty folder gives way to the built one.
    let moved = match fs::remove_dir(&datadir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("remove", &datadir, e)),
    }
    .and_then(|()| fs::rename(&staging, &datadir).map_err(|e| Error::io("rename", &staging, e)));
    take_back_marker(moved, &marker)
}

/// Refuses a link or non-folder: the server would follow it to data elsewhere.
fn refuse_linked_dir(dir: &Path) -> Result<()> {
    let reason = match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => "it is a symbolic link",
        Ok(meta) if !meta.is_dir() => "it is not a folder",
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("inspect", dir, e)),
    };
    Err(Error::NotPrivate {
        path: dir.to_path_buf(),
        reason: reason.to_owned(),
    })
}

fn postgresql_foreign(datadir: &Path) -> Error {
    Error::Internal(format!(
        "the PostgreSQL data folder {} holds data that CK Dev never finished \
         initializing; inspect it, or move it away to build a new one",
        datadir.display()
    ))
}

/// A marker left after a failed move would read as done.
fn take_back_marker(moved: Result<()>, marker: &Path) -> Result<()> {
    let Err(error) = moved else {
        return Ok(());
    };
    match fs::remove_file(marker) {
        Ok(()) => Err(error),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(error),
        Err(e) => Err(Error::Internal(format!(
            "{error}; the marker {} must be removed by hand before the next start, \
             as removing it failed: {e}",
            marker.display()
        ))),
    }
}

/// True when the next start initializes PostgreSQL, so the client waits longer.
/// False when it cannot tell.
pub(crate) fn postgresql_init_pending(paths: &Paths) -> bool {
    let Ok(installed) = crate::install::installed(paths) else {
        return false;
    };
    let Ok(Some(postgresql)) = registry::selected(paths, &installed, "postgresql") else {
        return false;
    };
    let Ok(major) = postgresql_major(postgresql) else {
        return false;
    };
    matches!(
        data_init(
            &paths.postgresql_data_dir(&major),
            &postgresql_initialized_path(paths, &major)
        ),
        Ok(DataInit::Build { .. })
    )
}

/// How long `initdb` may take: it writes and syncs a few dozen MB.
const INITDB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn remove_tree_if_present(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("remove", dir, e)),
    }
}

/// The line's ini. PHP keeps the last value of a key, so the D24 contract keys come after
/// the user's directives. Settings are re-checked here.
fn render_php_ini(paths: &Paths, line: &PhpLine) -> Result<String> {
    let settings = &line.settings;
    settings.validate().map_err(|invalid| {
        invalid_store(
            &php_settings::store_path(paths),
            format!("PHP {}: {invalid}", line.line),
        )
    })?;
    let ext = ConfigPath::new(&line.root.join("ext"))?;
    let cafile = ConfigPath::new(&line.root.join("etc").join("ssl").join("cert.pem"))?;
    let mut ini = format!(
        r#"; Generated by CK Dev for PHP {line} ({version}). Do not edit: this
; file is regenerated from the installed runtimes at every start.
"#,
        line = line.line,
        version = line.version,
    );
    let mut typed = php_ini_fields(&settings.ini);
    if let Some(zone) = &settings.ini.date_timezone {
        typed.push_str(&format!("date.timezone = \"{zone}\"\n"));
    }
    if !typed.is_empty() {
        ini.push_str("\n; The settings chosen in CK Dev; any other keeps PHP's own value.\n");
        ini.push_str(&typed);
    }
    if settings.ini.date_timezone.is_none() {
        ini.push_str(
            "\n; One deterministic setting, so the machine's own zone does not leak in.\n\
             date.timezone = UTC\n",
        );
    }
    // Before the directives, so a user's own sendmail_path wins.
    if let Some(command) = &line.sendmail {
        ini.push_str(&format!(
            "\n; Mail goes to Mailpit while it is installed, even while it is stopped.\n\
             sendmail_path = \"{command}\"\n"
        ));
    }
    // Each line ends in a newline, so the last cannot run into the contract keys.
    let directives: Vec<&str> = settings
        .directives
        .lines()
        .map(str::trim)
        .filter(|directive| !directive.is_empty())
        .collect();
    if !directives.is_empty() {
        ini.push_str("\n; Additional directives, as entered in CK Dev.\n");
        for directive in directives {
            ini.push_str(directive);
            ini.push('\n');
        }
    }
    ini.push_str(&format!(
        r#"
; The D24 relocation contract: nothing about the install location is baked
; into the PHP build, so the app passes these paths at run time. They come
; last, so a directive above never overrides them.
extension_dir = {ext}
openssl.cafile = {cafile}
curl.cainfo = {cafile}
include_path = "."
"#,
        ext = ext.php(),
        cafile = cafile.php(),
    ));
    if !line.extensions.load.is_empty() {
        ini.push_str(
            "\n; The build's default extensions (D9) and the ones turned on in CK Dev,\n\
             ; from its ck-runtime.json.\n",
        );
    }
    for load in &line.extensions.load {
        match load {
            php_manifest::Load::Shared(name) => ini.push_str(&format!("extension={name}\n")),
            php_manifest::Load::Zend(path) => ini.push_str(&format!(
                "zend_extension={}\n",
                ConfigPath::new(path)?.php()
            )),
        }
    }
    Ok(ini)
}

/// Every value is a number or a fixed word or constant, so none needs quoting.
fn php_ini_fields(ini: &PhpIni) -> String {
    let megabytes = |mb: u32| format!("{mb}M");
    let switch = |on: bool| if on { "On" } else { "Off" }.to_owned();
    let fields: [(&str, Option<String>); 10] = [
        (
            "memory_limit",
            ini.memory_limit_mb.map(|mb| match mb {
                -1 => "-1".to_owned(),
                mb => format!("{mb}M"),
            }),
        ),
        ("upload_max_filesize", ini.upload_max_filesize_mb.map(megabytes)),
        ("post_max_size", ini.post_max_size_mb.map(megabytes)),
        (
            "max_execution_time",
            ini.max_execution_time.map(|s| s.to_string()),
        ),
        ("max_input_time", ini.max_input_time.map(|s| s.to_string())),
        ("max_input_vars", ini.max_input_vars.map(|n| n.to_string())),
        ("display_errors", ini.display_errors.map(switch)),
        ("short_open_tag", ini.short_open_tag.map(switch)),
        ("opcache.enable", ini.opcache_enable.map(switch)),
        (
            "error_reporting",
            ini.error_reporting.map(|level| {
                match level {
                    ErrorReporting::All => "E_ALL",
                    ErrorReporting::NoDeprecated => "E_ALL & ~E_DEPRECATED",
                    ErrorReporting::ErrorsOnly => {
                        "E_ERROR | E_PARSE | E_CORE_ERROR | E_COMPILE_ERROR | E_USER_ERROR | E_RECOVERABLE_ERROR"
                    }
                }
                .to_owned()
            }),
        ),
    ];
    fields
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| format!("{key} = {value}\n")))
        .collect()
}

/// The line's FPM pool, on loopback TCP so the readiness probe can connect. Only the `pm`
/// keys the mode reads are written.
fn render_php_fpm(paths: &Paths, line: &PhpLine, adminer: Option<&AdminerServe>) -> Result<String> {
    let fpm = &line.settings.fpm;
    fpm.validate().map_err(|invalid| {
        invalid_store(
            &php_settings::store_path(paths),
            format!("PHP {}: {invalid}", line.line),
        )
    })?;
    let pool = fpm.effective();
    let mut pm = format!(
        "pm = {}\npm.max_children = {}\n",
        pool.pm.as_str(),
        pool.max_children
    );
    if pool.pm == PmMode::Dynamic {
        pm.push_str(&format!(
            "pm.start_servers = {}\npm.min_spare_servers = {}\npm.max_spare_servers = {}\n",
            pool.start_servers, pool.min_spare_servers, pool.max_spare_servers
        ));
    }
    if let Some(timeout) = fpm.request_terminate_timeout {
        pm.push_str(&format!("request_terminate_timeout = {timeout}\n"));
    }
    let port = ports::php_fpm(&line.line).expect("php_lines refused a line with no port");
    let id = fpm_service_id(&line.line);
    let pid = ConfigPath::new(&paths.run_dir().join(format!("{id}.pid")))?.php();
    let log = ConfigPath::new(&paths.service_log(&id))?.php();
    let adminer = match adminer {
        Some(adminer) => render_adminer_pool(paths, adminer)?,
        None => String::new(),
    };
    Ok(format!(
        r#"; Generated by CK Dev for PHP {line} ({version}). Do not edit: this
; file is regenerated from the installed runtimes at every start.
;
; The adapter starts php-fpm in the foreground, passing this file and the
; line's ini at run time (D24): php-fpm -p <prefix> -y <this file> -c <ini>
; -F. Every path below is absolute, so none depends on the prefix.

[global]
pid = {pid}
error_log = {log}

[www]
; Loopback TCP only (D20): the manager's readiness probe connects here.
listen = 127.0.0.1:{port}
listen.allowed_clients = 127.0.0.1
{pm}; Worker stderr reaches the service log instead of /dev/null.
catch_workers_output = yes
{adminer}"#,
        line = line.line,
        version = line.version,
        pid = pid,
        log = log,
        port = port,
        pm = pm,
        adminer = adminer,
    ))
}

/// Adminer's own pool, because FPM keeps `PHP_ADMIN_VALUE` in a worker for later requests,
/// which would move the sites' sessions. Adminer unserializes files in its temporary
/// folder, so never a shared `/tmp`.
fn render_adminer_pool(paths: &Paths, adminer: &AdminerServe) -> Result<String> {
    let socket = ConfigPath::new(&adminer.socket)?.php();
    let sessions = ConfigPath::new(&adminer_sessions_dir(paths))?.php();
    let tmp = ConfigPath::new(&adminer_tmp_dir(paths))?.php();
    Ok(format!(
        r#"
[adminer]
; Adminer alone (build/adminer): only Nginx reaches this private socket.
listen = {socket}
listen.mode = 0600
pm = ondemand
pm.max_children = 4
pm.process_idle_timeout = 60s
php_admin_value[session.save_path] = {sessions}
php_admin_value[upload_tmp_dir] = {tmp}
php_admin_value[sys_temp_dir] = {tmp}
catch_workers_output = yes
"#
    ))
}

/// `nginx.conf`: phpMyAdmin (or an empty folder) on localhost, Adminer's block when served,
/// and one server block per site. `missing` sites answer 503. Settings are re-checked and
/// reach the http block only.
fn render_nginx(
    paths: &Paths,
    php: &[PhpLine],
    settings: &NginxSettings,
    tools: &WebTools,
    sites: &[Site],
    missing: &[&str],
) -> Result<String> {
    Ok(render_nginx_parts(paths, php, settings, tools, sites, missing)?.text)
}

/// [`render_nginx`], with the lines of the sites' custom rules.
fn render_nginx_parts(
    paths: &Paths,
    php: &[PhpLine],
    settings: &NginxSettings,
    tools: &WebTools,
    sites: &[Site],
    missing: &[&str],
) -> Result<NginxConf> {
    settings
        .validate()
        .map_err(|invalid| invalid_store(&Service::Nginx.store_path(paths), invalid))?;
    let http_limits = nginx_http_limits(settings);
    let mut upstreams = php
        .iter()
        .map(|line| {
            format!(
                "    upstream {name} {{\n        server 127.0.0.1:{port};\n    }}\n",
                name = upstream_name(&line.line),
                port = ports::php_fpm(&line.line).expect("php_lines refused a line with no port"),
            )
        })
        .collect::<String>();
    if upstreams.is_empty() {
        upstreams = "    # No PHP line is installed yet, so there is no upstream.\n".to_owned();
    }
    // Slug order keeps the bytes stable. HTTPS needs the site's HTTPS on and its certificate
    // pair issued.
    let mut sorted: Vec<&Site> = sites.iter().collect();
    sorted.sort_unstable_by(|a, b| a.slug.cmp(&b.slug));
    let mut site_servers = String::new();
    let mut custom_rules = Vec::new();
    let mut any_https = false;
    for site in sorted {
        let folder_missing = missing.contains(&site.slug.as_str());
        let has_pair =
            paths.site_cert_file(&site.slug).exists() && paths.site_key_file(&site.slug).exists();
        let https = site.https && has_pair;
        any_https |= https;
        let schemes: &[bool] = if https { &[false, true] } else { &[false] };
        for &tls in schemes {
            let (block, rules) = render_site_server(paths, site, php, tls, folder_missing)?;
            if let Some(rules) = rules {
                let before = site_servers.matches('\n').count();
                custom_rules.push((site.slug.clone(), before + rules.start..before + rules.end));
            }
            site_servers.push_str(&block);
        }
    }
    if any_https {
        // Nginx 1.19.4 and later: no certificate is needed to refuse.
        site_servers.push_str(&format!(
            r#"    # Any other name on the HTTPS port: the handshake is refused, so
    # no site's certificate answers for a name it does not carry.
    server {{
        listen 127.0.0.1:{tls} ssl default_server;
        ssl_protocols TLSv1.2 TLSv1.3;
        ssl_reject_handshake on;
    }}
"#,
            tls = ports::HTTPS,
        ));
    }
    let (root, extra_params, denied) = match &tools.phpmyadmin {
        Some(folder) => (
            ConfigPath::new(folder)?.nginx()?,
            format!(
                "            fastcgi_param CK_PMA_CONFIG {};\n",
                ConfigPath::new(&phpmyadmin_config_path(paths))?.nginx()?
            ),
            "libraries|templates|vendor|setup|examples|sql",
        ),
        None => (
            ConfigPath::new(&phpmyadmin_web_dir(paths))?.nginx()?,
            String::new(),
            "libraries|templates|vendor|setup",
        ),
    };
    let php_location = match php.last() {
        Some(newest) => format!(
            "        # phpMyAdmin runs on the newest installed PHP line.\n        {}",
            php_fastcgi_location(&upstream_name(&newest.line), &extra_params)
        ),
        None => r#"        # Never serve PHP source as a static file.
        location ~* \.php(?:/|$) {
            return 404;
        }
"#
        .to_owned(),
    };
    let adminer = match &tools.adminer {
        Some(adminer) => render_adminer_server(adminer)?,
        None => String::new(),
    };
    let id = ServiceId::new("nginx").expect("\"nginx\" is a valid service id");
    let pid = ConfigPath::new(&paths.run_dir().join(format!("{id}.pid")))?.nginx()?;
    let log = ConfigPath::new(&paths.service_log(&id))?.nginx()?;
    let text = format!(
        r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts nginx with this file
# only.

worker_processes 1;
pid {pid};
error_log {log};

events {{
    worker_connections 256;
}}

http {{
    # The mime types phpMyAdmin's pages use, inlined so the file needs
    # nothing from the runtime's own folder.
    types {{
        text/html html htm;
        text/css css;
        text/javascript js;
        application/json json;
        image/png png;
        image/jpeg jpg jpeg;
        image/gif gif;
        image/svg+xml svg svgz;
        image/x-icon ico;
        font/woff woff;
        font/woff2 woff2;
    }}
    default_type application/octet-stream;

    access_log off;
{http_limits}    # phpMyAdmin's imports run long.
    fastcgi_read_timeout {read_timeout}s;

    # One upstream per installed PHP line, on its fixed port.
{upstreams}
    # Any other name on the web port: the connection is closed, so an
    # unknown host never reaches phpMyAdmin or a site.
    server {{
        listen 127.0.0.1:{web} default_server;
        server_name _;
        return 444;
    }}

    server {{
        listen 127.0.0.1:{web};
        server_name localhost 127.0.0.1;
        root {root};
        index index.php index.html;

        # phpMyAdmin's own files must never be served.
        location ~* ^/config\.inc\.php$ {{
            deny all;
        }}
        # The scratch folder the generated config.inc.php names.
        location ~* ^/tmp(?:/|$) {{
            deny all;
        }}
        location ~* ^/({denied})(?:/|$) {{
            deny all;
        }}
        location ~ /\. {{
            deny all;
        }}

        location / {{
            try_files $uri/ =404;
        }}

{php_location}
        # Deny alternate source extensions and script backups even if their
        # final extension would otherwise be served as a public asset.
        location ~* \.(?:php[0-9]*[st]?|phtml|phtm?|phar|inc)(?:[.~]|$) {{
            return 404;
        }}
        location ~* \.(?:css|gif|html?|ico|jpe?g|js|png|svgz?|webp|woff2?)$ {{
            try_files $uri =404;
        }}
    }}
{adminer}{site_servers}}}
"#,
        pid = pid,
        log = log,
        web = ports::WEB,
        upstreams = upstreams,
        php_location = php_location,
        root = root,
        denied = denied,
        adminer = adminer,
        site_servers = site_servers,
        http_limits = http_limits,
        read_timeout = FASTCGI_READ_TIMEOUT,
    );
    let above = text
        .rfind(&site_servers)
        .map_or(0, |at| text[..at].matches('\n').count());
    for (_, lines) in &mut custom_rules {
        *lines = above + lines.start..above + lines.end;
    }
    Ok(NginxConf { text, custom_rules })
}

/// The http block's limits. A site with its own upload limits overrides the body size
/// ([`site_php_limits`]).
fn nginx_http_limits(settings: &NginxSettings) -> String {
    let body = settings
        .client_max_body_size_mb
        .or(NginxSettings::defaults().client_max_body_size_mb)
        .unwrap_or_default();
    let mut limits = format!("    client_max_body_size {body}m;\n");
    if let Some(seconds) = settings.keepalive_timeout {
        limits.push_str(&format!("    keepalive_timeout {seconds}s;\n"));
    }
    limits
}

/// Static, with no path: the visitor may not be the site's owner.
const FOLDER_STUB: &str = "This site's folder can't be served. Open CK Dev to see why.";

/// One site's server block (D11). It answers 503 if its folders break a rule or its PHP
/// line is missing. Dotfiles are never served.
///
/// Also returns the 1-based lines that hold the custom rules.
fn render_site_server(
    paths: &Paths,
    site: &Site,
    php: &[PhpLine],
    https: bool,
    folder_missing: bool,
) -> Result<(String, Option<Range<usize>>)> {
    ports::php_fpm(&site.php_line)
        .expect("site validation refused a PHP line with no fixed FPM port");
    // An unserved site never names its folder, which Nginx may not be able to read.
    let root = if folder_missing {
        String::new()
    } else {
        format!(
            "        root {};\n        index index.php index.html;\n",
            ConfigPath::site(&site.web_root())?.nginx()?
        )
    };
    let served = php.iter().find(|candidate| candidate.line == site.php_line);
    let logs = format!(
        "\n        access_log {access};\n        error_log {error};\n",
        access = ConfigPath::new(&paths.site_access_log(&site.slug))?.nginx()?,
        error = ConfigPath::new(&paths.site_error_log(&site.slug))?.nginx()?,
    );
    let head = if https {
        let cert = ConfigPath::new(&paths.site_cert_file(&site.slug))?.nginx()?;
        let key = ConfigPath::new(&paths.site_key_file(&site.slug))?.nginx()?;
        format!(
            r#"    # Site {slug}: served on PHP {line}, over HTTPS.
    server {{
        listen 127.0.0.1:{tls} ssl;
        server_name {domain};
{root}{logs}
        ssl_certificate {cert};
        ssl_certificate_key {key};
        ssl_protocols TLSv1.2 TLSv1.3;
"#,
            slug = site.slug,
            line = site.php_line,
            tls = ports::HTTPS,
            domain = site.domain(),
            root = root,
            logs = logs,
            cert = cert,
            key = key,
        )
    } else {
        format!(
            r#"    # Site {slug}: served on PHP {line}.
    server {{
        listen 127.0.0.1:{web};
        server_name {domain};
{root}{logs}"#,
            slug = site.slug,
            line = site.php_line,
            web = ports::WEB,
            domain = site.domain(),
            root = root,
            logs = logs,
        )
    };
    if folder_missing {
        // A fixed text, never the path.
        let block = format!(
            r#"{head}
        # The site's folders break a folder rule; every path answers 503
        # until they are fixed or the site points at other folders.
        location / {{
            default_type text/plain;
            return 503 "{stub}";
        }}
    }}
"#,
            head = head,
            stub = FOLDER_STUB,
        );
        return Ok((block, None));
    }
    let Some(served) = served else {
        let block = format!(
            r#"{head}
        # PHP {line} is not installed; every path answers 503 until it is,
        # and the app shows what is missing.
        location / {{
            return 503;
        }}
    }}
"#,
            head = head,
            line = site.php_line,
        );
        return Ok((block, None));
    };
    let mut block = format!(
        r#"{head}{limits}
        # Dotfiles such as .env or .htaccess are never served.
        location ~ /\. {{
            deny all;
        }}
"#,
        head = head,
        limits = site_php_limits(&served.line, &served.settings.ini),
    );
    // Nginx takes the first matching regex location, so these come before the site's rules
    // and cannot be shadowed.
    block.push_str("        ");
    block.push_str(&php_fastcgi_location(&upstream_name(&site.php_line), ""));
    block.push_str(
        r#"        # Deny alternate source extensions and script backups even if their
        # final extension would otherwise be served as a public asset.
        location ~* \.(?:php[0-9]*[st]?|phtml|phtm?|phar|inc)(?:[.~]|$) {
            return 404;
        }
"#,
    );
    block.push_str(&format!(
        "\n        # URL rewrite ({}), set in CK Dev\n",
        site.rewrite.preset_id()
    ));
    let rules = site.rewrite.rules();
    let continued = crate::site::rewrite::continued_lines(rules);
    let first = 1 + block.matches('\n').count();
    for (index, line) in rules.lines().enumerate() {
        // An indent would become part of the word the line continues.
        if !line.is_empty() && continued.binary_search(&(index + 1)).is_err() {
            block.push_str("        ");
        }
        block.push_str(line);
        block.push('\n');
    }
    let custom = matches!(site.rewrite, Rewrite::Custom { .. })
        .then(|| first..first + rules.lines().count());
    block.push_str("    }\n");
    Ok((block, custom))
}

/// The http block's `fastcgi_read_timeout`, in seconds, which a site's
/// own value never goes below.
const FASTCGI_READ_TIMEOUT: u32 = 300;

/// What a site's `fastcgi_read_timeout` adds to its line's
/// `max_execution_time`, so PHP stops a script before Nginx gives up.
const FASTCGI_READ_MARGIN: u32 = 60;

/// `max_execution_time` 0 means a day: Nginx has no "no limit" read timeout.
const NO_TIME_LIMIT: u32 = 86_400;

/// Nginx limits that follow the PHP line's settings, only when set. The read timeout never
/// goes below 300 s, since on Linux `max_execution_time` counts CPU time only.
fn site_php_limits(line: &str, ini: &PhpIni) -> String {
    let mut limits = String::new();
    if ini.post_max_size_mb.is_some() || ini.upload_max_filesize_mb.is_some() {
        let defaults = PhpIni::defaults();
        let post = ini.post_max_size_mb.or(defaults.post_max_size_mb);
        let upload = ini
            .upload_max_filesize_mb
            .or(defaults.upload_max_filesize_mb);
        let body = post.max(upload).unwrap_or_default();
        limits.push_str(&format!("        client_max_body_size {body}m;\n"));
    }
    if let Some(seconds) = ini.max_execution_time {
        let run = if seconds == 0 { NO_TIME_LIMIT } else { seconds };
        let timeout = (run + FASTCGI_READ_MARGIN).max(FASTCGI_READ_TIMEOUT);
        limits.push_str(&format!("        fastcgi_read_timeout {timeout}s;\n"));
    }
    if limits.is_empty() {
        return limits;
    }
    format!("\n        # PHP {line}'s upload and run-time limits, set in CK Dev.\n{limits}")
}

/// The PHP location shared by phpMyAdmin and every site; `extra` adds lines.
fn php_fastcgi_location(upstream: &str, extra: &str) -> String {
    format!(
        r#"location ~* \.php(?:/|$) {{
            try_files $uri =404;
            fastcgi_pass {upstream};
{params}{extra}        }}
"#,
        upstream = upstream,
        params = fastcgi_params("$request_filename", "$fastcgi_script_name"),
        extra = extra,
    )
}

/// One parameter list for sites, phpMyAdmin and Adminer.
fn fastcgi_params(script_filename: &str, script_name: &str) -> String {
    format!(
        r#"            fastcgi_param SCRIPT_FILENAME {script_filename};
            fastcgi_param QUERY_STRING $query_string;
            fastcgi_param REQUEST_METHOD $request_method;
            fastcgi_param CONTENT_TYPE $content_type;
            fastcgi_param CONTENT_LENGTH $content_length;
            fastcgi_param SCRIPT_NAME {script_name};
            fastcgi_param REQUEST_URI $request_uri;
            fastcgi_param DOCUMENT_URI $document_uri;
            fastcgi_param DOCUMENT_ROOT $document_root;
            fastcgi_param SERVER_PROTOCOL $server_protocol;
            fastcgi_param REQUEST_SCHEME $scheme;
            fastcgi_param HTTPS $https if_not_empty;
            fastcgi_param GATEWAY_INTERFACE CGI/1.1;
            fastcgi_param SERVER_SOFTWARE nginx/$nginx_version;
            fastcgi_param REMOTE_ADDR $remote_addr;
            fastcgi_param REMOTE_PORT $remote_port;
            fastcgi_param SERVER_ADDR $server_addr;
            fastcgi_param SERVER_PORT $server_port;
            fastcgi_param SERVER_NAME $server_name;
            fastcgi_param REDIRECT_STATUS 200;
"#
    )
}

/// Adminer's server block. It answers only its own name and is never the default server, so
/// another name pointed at 127.0.0.1 cannot reach it. The script path is fixed, never built
/// from the URI.
fn render_adminer_server(adminer: &AdminerServe) -> Result<String> {
    let static_root = ConfigPath::new(&adminer.root.join("adminer"))?.nginx()?;
    let entry = ConfigPath::new(&adminer.root.join("index.php"))?.nginx()?;
    let socket = ConfigPath::new(&adminer.socket)?.nginx_unix()?;
    let mut settings = String::new();
    if let Some(password) = adminer.postgresql {
        settings.push_str(&format!(
            "            fastcgi_param CK_ADMINER_PG_PORT {};\n            {}\n",
            ports::POSTGRESQL,
            adminer_pg_mode_line(password)
        ));
    }
    if adminer.redis {
        settings.push_str(&format!(
            "            fastcgi_param CK_ADMINER_REDIS_PORT {};\n",
            ports::VALKEY
        ));
    }
    Ok(format!(
        r#"{ADMINER_HEADER}{line}: its own name only, never the default server.
{opening}        root {static_root};

        location ^~ /static/ {{
            try_files $uri =404;
        }}
        # Every other request runs CK Dev's entry, whatever the URI names.
        location / {{
            fastcgi_pass {socket};
{params}{settings}        }}
    }}
"#,
        line = adminer.line,
        opening = adminer_server_opening(),
        params = fastcgi_params(&entry, "/index.php"),
    ))
}

/// The start of Adminer's block comment.
const ADMINER_HEADER: &str = "    # Adminer, on PHP ";

fn adminer_server_opening() -> String {
    format!(
        "    server {{\n        listen 127.0.0.1:{};\n        server_name {};\n",
        ports::WEB,
        crate::adminer::HOST
    )
}

/// The line that tells Adminer's entry whether PostgreSQL asks for a
/// password.
fn adminer_pg_mode_line(password: bool) -> String {
    format!(
        "fastcgi_param CK_ADMINER_PG_PASSWORD {};",
        if password { "on" } else { "off" }
    )
}

/// `conf` with only Adminer's PostgreSQL login mode changed, so other pending changes wait
/// for the next start. `None` when nothing changes. Adminer's header comes before any
/// site's, so a custom rule cannot pose as it.
pub(crate) fn with_adminer_pg_mode(conf: &str, password: bool) -> Option<String> {
    let header = conf.find(&format!("\n{ADMINER_HEADER}"))? + 1;
    let after_comment = header + conf[header..].find('\n')? + 1;
    if !conf[after_comment..].starts_with(&adminer_server_opening()) {
        return None;
    }
    let end = after_comment + conf[after_comment..].find("\n    }\n")?;
    let block = &conf[after_comment..end];
    let want = format!("            {}\n", adminer_pg_mode_line(password));
    let other = format!("            {}\n", adminer_pg_mode_line(!password));
    if block.matches(&other).count() != 1 || block.contains(&want) {
        return None;
    }
    let at = after_comment + block.find(&other)?;
    Some(format!(
        "{}{want}{}",
        &conf[..at],
        &conf[at + other.len()..]
    ))
}

/// `mysql.cnf`, loopback only (D20). `[client]` has no host, so stop uses the socket as
/// `root@localhost`. User settings come first: MySQL takes the last value, so ours win.
fn render_mysql(paths: &Paths, settings: &MysqlSettings) -> Result<String> {
    render_mysql_on(paths, settings, ports::MYSQL)
}

/// [`render_mysql`] on `port`: the contract tests keep off the fixed one.
pub(crate) fn render_mysql_on(
    paths: &Paths,
    settings: &MysqlSettings,
    port: u16,
) -> Result<String> {
    settings
        .validate()
        .map_err(|invalid| invalid_store(&Service::Mysql.store_path(paths), invalid))?;
    let user = mysql_settings_lines(settings);
    let id = ServiceId::new("mysql").expect("\"mysql\" is a valid service id");
    let datadir = ConfigPath::new(&paths.mysql_data_dir())?.mysql();
    let socket = ConfigPath::new(&paths.run_dir().join("mysql.sock"))?.mysql();
    let pid = ConfigPath::new(&paths.run_dir().join(format!("{id}.pid")))?.mysql();
    let log = ConfigPath::new(&paths.service_log(&id))?.mysql();
    Ok(format!(
        r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts mysqld with
# --defaults-file=<this file>.

[client]
# No host: MySQL's tools take the local socket as root@localhost, which the
# one-time initialization creates with no password, so mysqladmin shutdown
# needs no credentials. Apps connect with -h 127.0.0.1, where the same
# initialization's root@127.0.0.1 answers (D20: loopback only), with no
# password unless the user set one; root@localhost never has one.
port = {port}
socket = {socket}

[mysqld]
{user}bind-address = 127.0.0.1
# MySQL 8's X protocol is off: nothing in CK Dev speaks it, and its own
# socket and port would let any local user in as root@localhost (D59). A
# MariaDB runtime, if one is ever shipped, needs this file changed.
mysqlx = OFF
port = {port}
# The datadir lives outside runtimes/, so upgrades and uninstalls never
# touch the databases.
datadir = {datadir}
socket = {socket}
pid-file = {pid}
log-error = {log}
skip-name-resolve
"#,
        port = port,
        datadir = datadir,
        socket = socket,
        pid = pid,
        log = log,
        user = user,
    ))
}

fn mysql_settings_lines(settings: &MysqlSettings) -> String {
    let mut lines = String::new();
    if let Some(connections) = settings.max_connections {
        lines.push_str(&format!("max_connections = {connections}\n"));
    }
    if let Some(mb) = settings.innodb_buffer_pool_size_mb {
        lines.push_str(&format!("innodb_buffer_pool_size = {mb}M\n"));
    }
    if let Some(mb) = settings.max_allowed_packet_mb {
        lines.push_str(&format!("max_allowed_packet = {mb}M\n"));
    }
    if lines.is_empty() {
        return lines;
    }
    format!("# Set in CK Dev. They come first, so the fixed lines below win.\n{lines}")
}

/// `valkey.conf`, loopback only (D20). The `enable-*` lines refuse commands that change
/// file locations, load code or debug the server.
pub(crate) fn render_valkey(paths: &Paths, port: u16) -> Result<String> {
    let dir = ConfigPath::new(&paths.valkey_data_dir())?.valkey();
    Ok(format!(
        r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts valkey-server with
# this file.

# Loopback only (D20). There is no password, so protected mode stays on.
bind 127.0.0.1
protected-mode yes
port {port}
daemonize no
# The data lives outside runtimes/, so upgrades and uninstalls never touch it.
dir {dir}
logfile ""
save 3600 1 300 100 60 10000
appendonly no
enable-protected-configs no
enable-debug-command no
enable-module-command no
"#
    ))
}

/// Settings PostgreSQL must keep (D20). The adapter also passes each with `-c`, which
/// outranks `ALTER SYSTEM`. With no socket folder the server listens on TCP only.
pub(crate) fn postgresql_fixed(paths: &Paths, port: u16) -> Result<Vec<(&'static str, String)>> {
    let directories = match postgresql_socket_dir(paths, port)? {
        Some(run) => format!("\"{}\"", ConfigPath::new(&run)?.0.replace('"', "\"\"")),
        None => String::new(),
    };
    Ok(vec![
        ("listen_addresses", "127.0.0.1".to_owned()),
        ("port", port.to_string()),
        ("unix_socket_directories", directories),
        ("unix_socket_permissions", "0700".to_owned()),
        ("hba_file", ConfigPath::new(&postgresql_hba_path(paths))?.0),
    ])
}

/// `<data>/run`, or `None` when the socket path is too long for the kernel.
pub(crate) fn postgresql_socket_dir(paths: &Paths, port: u16) -> Result<Option<PathBuf>> {
    let run = paths.run_dir();
    let socket = format!("{}/.s.PGSQL.{port}", ConfigPath::new(&run)?.0);
    Ok((socket.len() <= UNIX_SOCKET_PATH_MAX).then_some(run))
}

/// Longest socket path: `sun_path` less its NUL (108 on Linux, 104 on macOS and BSD).
#[cfg(target_os = "linux")]
const UNIX_SOCKET_PATH_MAX: usize = 107;
#[cfg(not(target_os = "linux"))]
const UNIX_SOCKET_PATH_MAX: usize = 103;

/// `postgresql.conf`. UTC and the C locale keep the file the same on every machine. The
/// data folder is passed with `-D`, not named here.
pub(crate) fn render_postgresql(paths: &Paths, port: u16) -> Result<String> {
    let mut fixed = String::new();
    for (name, value) in postgresql_fixed(paths, port)? {
        let value = match name {
            "port" | "unix_socket_permissions" => value,
            _ => postgresql_string(&value),
        };
        fixed.push_str(&format!("{name} = {value}\n"));
    }
    Ok(format!(
        r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts postgres with
# -D <data folder> -c config_file=<this file>, and passes the first five
# settings on its command line too, so ALTER SYSTEM cannot change them.

# Loopback TCP and a private socket folder only (D20). An empty
# unix_socket_directories means the folder's path was too long for a socket.
{fixed}
# The values initdb writes for a small machine.
max_connections = 100
shared_buffers = 128MB
dynamic_shared_memory_type = posix
max_wal_size = 1GB
min_wal_size = 80MB

# The log goes to standard error, which CK Dev writes to the service log.
logging_collector = off
log_destination = 'stderr'
log_timezone = 'UTC'

# The same on every machine: UTC and the C locale.
datestyle = 'iso, mdy'
timezone = 'UTC'
lc_messages = 'C'
lc_monetary = 'C'
lc_numeric = 'C'
lc_time = 'C'
default_text_search_config = 'pg_catalog.english'
"#
    ))
}

/// `pg_hba.conf`: the private socket never asks for a password; 127.0.0.1 asks only when
/// `password` is set (D20).
pub(crate) fn render_postgresql_hba(password: bool) -> String {
    if password {
        return r#"# Generated by CK Dev. Do not edit: this file is regenerated at every start.
# No password on the private socket; 127.0.0.1 asks for the password set in
# CK Dev. The server listens nowhere else.

# TYPE  DATABASE  USER  ADDRESS       METHOD
local   all       all                 trust
host    all       all   127.0.0.1/32  scram-sha-256
"#
        .to_owned();
    }
    r#"# Generated by CK Dev. Do not edit: this file is regenerated at every start.
# No password on the private socket and on 127.0.0.1, the only places the
# server listens. Set a password in CK Dev to have 127.0.0.1 ask for one.

# TYPE  DATABASE  USER  ADDRESS       METHOD
local   all       all                 trust
host    all       all   127.0.0.1/32  trust
"#
    .to_owned()
}

/// Writes `pg_hba.conf` for `password` while the engine runs; the server
/// reads it at its next reload.
pub(crate) fn write_postgresql_hba(paths: &Paths, password: bool) -> Result<()> {
    layout::ensure_private_dir(&paths.config_dir())?;
    layout::write_atomic(
        &postgresql_hba_path(paths),
        render_postgresql_hba(password).as_bytes(),
    )
}

/// `value` as a single-quoted postgresql.conf string: `\` and `'` escaped,
/// as its scanner reads them back.
fn postgresql_string(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

/// The `sendmail_path` command for Mailpit. PHP runs it through `/bin/sh`.
///
/// Errors: a path that cannot be quoted safely returns a note for the log.
pub(crate) fn sendmail_command(program: &Path, smtp: u16) -> std::result::Result<String, String> {
    let skip = |why: String| {
        format!("PHP's sendmail_path is left unset, so mail does not reach Mailpit: {why}")
    };
    let text = program.to_str().ok_or_else(|| {
        skip(format!(
            "the Mailpit path {} is not valid UTF-8",
            escape_untrusted(&program.to_string_lossy())
        ))
    })?;
    if let Some(c) = text
        .chars()
        .find(|c| matches!(c, '\'' | '"' | '\\' | '$') || c.is_control())
    {
        return Err(skip(format!(
            "the Mailpit path {} holds {c:?}, which cannot be quoted safely",
            escape_untrusted(text)
        )));
    }
    Ok(format!("'{text}' sendmail -S 127.0.0.1:{smtp}"))
}

/// phpMyAdmin's config: logs in as `root@localhost` over MySQL's private socket (D59).
/// Nginx's host allow-list limits this passwordless root to loopback names.
fn render_phpmyadmin(paths: &Paths, secret: &[u8; 32]) -> Result<String> {
    let temp = ConfigPath::new(&phpmyadmin_tmp_dir(paths))?.php_code();
    let socket = ConfigPath::new(&paths.run_dir().join("mysql.sock"))?.php_code();
    Ok(format!(
        r#"<?php
// Generated by CK Dev. Do not edit: this file is regenerated from the
// installed runtimes at every start.

// phpMyAdmin's encryption key: random once per profile, stored in
// <data>/state/phpmyadmin-secret, and reused across regenerations.
$cfg['blowfish_secret'] = '{secret}';
$i = 1;
// MySQL's private socket, where root@localhost never has a password; a
// password set for apps on 127.0.0.1 does not apply here.
$cfg['Servers'][$i]['auth_type'] = 'config';
$cfg['Servers'][$i]['host'] = 'localhost';
$cfg['Servers'][$i]['socket'] = {socket};
$cfg['Servers'][$i]['user'] = 'root';
$cfg['Servers'][$i]['password'] = '';
$cfg['Servers'][$i]['AllowNoPassword'] = true;
// phpMyAdmin's scratch folder; Nginx refuses /tmp/.
$cfg['TempDir'] = {temp};
// No calls home: the app makes no unrequested network calls.
$cfg['VersionCheck'] = false;
$cfg['SendErrorReports'] = 'never';
// No configuration storage database is set up, so its notice is noise.
$cfg['PmaNoRelation_DisableWarning'] = true;
"#,
        secret = hex(secret),
        socket = socket,
        temp = temp,
    ))
}

/// The service id of one PHP line: `php-8-5` for `8.5`.
pub(crate) fn fpm_service_id(line: &str) -> ServiceId {
    ServiceId::new(format!("php-{}", line.replace('.', "-")))
        .expect("a PHP line id is a valid service id")
}

/// The Nginx upstream name of one PHP line: `php_8_5` for `8.5`.
fn upstream_name(line: &str) -> String {
    format!("php_{}", line.replace('.', "_"))
}

/// `<data>/web/phpmyadmin`: the empty root Nginx's localhost server
/// serves while phpMyAdmin is not installed, and the parent of its
/// scratch folder.
fn phpmyadmin_web_dir(paths: &Paths) -> PathBuf {
    paths.web_dir().join("phpmyadmin")
}

/// `<data>/web/phpmyadmin/tmp`: phpMyAdmin's scratch folder, named by the
/// generated config. Nginx refuses requests under `/tmp/`.
fn phpmyadmin_tmp_dir(paths: &Paths) -> PathBuf {
    phpmyadmin_web_dir(paths).join("tmp")
}

/// `<data>/web/adminer`: the parent of Adminer's private folders. Nginx
/// serves nothing from it.
fn adminer_web_dir(paths: &Paths) -> PathBuf {
    paths.web_dir().join("adminer")
}

/// `<data>/web/adminer/sessions`: the session folder of Adminer's pool.
fn adminer_sessions_dir(paths: &Paths) -> PathBuf {
    adminer_web_dir(paths).join("sessions")
}

/// `<data>/web/adminer/tmp`: the temporary folder of Adminer's pool.
fn adminer_tmp_dir(paths: &Paths) -> PathBuf {
    adminer_web_dir(paths).join("tmp")
}

/// Adminer's private socket, or `None` when too long for the kernel: FPM could not bind it
/// and would stop the whole line.
pub(crate) fn adminer_socket(paths: &Paths) -> Result<Option<PathBuf>> {
    let socket = paths.run_dir().join("php-adminer.sock");
    let fits = ConfigPath::new(&socket)?.0.len() <= UNIX_SOCKET_PATH_MAX;
    Ok(fits.then_some(socket))
}

/// A path validated for the generated configs. The data folder may hold spaces, quotes or
/// `$`, so every path goes through here before it is quoted. On Windows `\` becomes `/`;
/// on Unix a backslash is a filename character and stays.
#[derive(Debug)]
struct ConfigPath(String);

impl ConfigPath {
    fn new(path: &Path) -> Result<Self> {
        Self::checked(path, "data folder")
    }

    /// [`new`](Self::new) for a site's served folder, which the user
    /// chose: an error names it as a site folder.
    fn site(path: &Path) -> Result<Self> {
        Self::checked(path, "site folder")
    }

    fn checked(path: &Path, kind: &str) -> Result<Self> {
        let text = path.to_str().ok_or_else(|| {
            Error::Internal(format!(
                "the {kind} path {} is not valid UTF-8 and cannot be written into a config",
                path.to_string_lossy().escape_debug()
            ))
        })?;
        if let Some(control) = text.chars().find(|c| c.is_control()) {
            return Err(Error::Internal(format!(
                "the {kind} path {} holds the control character {control:?} and cannot be written into a config",
                text.escape_debug()
            )));
        }
        Ok(Self(text.replace(std::path::MAIN_SEPARATOR_STR, "/")))
    }

    /// Double-quoted for Nginx. Errors: Nginx cannot escape `$`, so such a path is refused.
    fn nginx(&self) -> Result<String> {
        if self.0.contains('$') {
            return Err(Error::Internal(format!(
                "the path {} holds a '$', which Nginx would read as a variable; \
                 CK Dev cannot serve from it",
                self.0.escape_debug()
            )));
        }
        Ok(self.double_quoted(&[]))
    }

    /// [`nginx`](Self::nginx) for a Unix socket address: `"unix:<path>"`.
    fn nginx_unix(&self) -> Result<String> {
        let quoted = self.nginx()?;
        Ok(format!("\"unix:{}", &quoted[1..]))
    }

    /// A MySQL option file expands nothing and `\$` is invalid there, so `$` stays.
    fn mysql(&self) -> String {
        self.double_quoted(&[])
    }

    /// valkey.conf expands nothing: only `\` and `"` are escaped.
    fn valkey(&self) -> String {
        self.double_quoted(&[])
    }

    /// PHP expands `$`, so it is escaped too.
    fn php(&self) -> String {
        self.double_quoted(&['$'])
    }

    /// Single-quoted PHP: `$` is literal, so only `\` and `'` are escaped.
    fn php_code(&self) -> String {
        let mut quoted = String::with_capacity(self.0.len() + 2);
        quoted.push('\'');
        for c in self.0.chars() {
            if c == '\\' || c == '\'' {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('\'');
        quoted
    }

    fn double_quoted(&self, extra: &[char]) -> String {
        let mut quoted = String::with_capacity(self.0.len() + 2);
        quoted.push('"');
        for c in self.0.chars() {
            if c == '\\' || c == '"' || extra.contains(&c) {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }
}

/// 32 random bytes, created once. A file of another length is refused, not replaced.
fn phpmyadmin_secret(paths: &Paths) -> Result<[u8; 32]> {
    let path = paths.phpmyadmin_secret_file();
    match fs::read(&path) {
        Ok(bytes) => bytes.try_into().map_err(|bytes: Vec<u8>| {
            Error::Internal(format!(
                "{} holds {} bytes, not the 32 of phpMyAdmin's blowfish_secret",
                path.display(),
                bytes.len()
            ))
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut secret = [0u8; 32];
            getrandom::fill(&mut secret)
                .map_err(|e| Error::Internal(format!("cannot read the OS randomness: {e}")))?;
            layout::write_atomic(&path, &secret)?;
            Ok(secret)
        }
        Err(e) => Err(Error::io("read", &path, e)),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn fixture_paths() -> Paths {
        Paths {
            home: PathBuf::from("/ck-fixture-home"),
            data: PathBuf::from("/ck-fixture/Application Support"),
            profile: Profile::Isolated,
        }
    }

    fn installed(name: &str, versions: &[&str]) -> Vec<InstalledRuntime> {
        let name = RuntimeName::new(name).unwrap();
        versions
            .iter()
            .map(|version| InstalledRuntime {
                name: name.clone(),
                version: RuntimeVersion::new(*version).unwrap(),
            })
            .collect()
    }

    fn test_secret() -> [u8; 32] {
        core::array::from_fn(|i| i as u8)
    }

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        (root, paths)
    }

    fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let mut entries: Vec<_> = fs::read_dir(dir).unwrap().collect();
            entries.sort_by_key(|entry| entry.as_ref().unwrap().file_name());
            for entry in entries {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    walk(&path, out);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, &mut out);
        out
    }

    #[test]
    fn the_mysql_gate_reads_the_marker_not_the_datadir() {
        let (_root, paths) = profile("mysql-gate-done");
        fs::write(mysql_initialized_path(&paths), b"initialized\n").unwrap();
        fs::write(paths.mysql_data_dir().join("mysql"), b"schema").unwrap();
        assert!(matches!(mysql_init(&paths).unwrap(), DataInit::Done));
        assert!(!mysql_init_pending(&paths));

        let (_root, paths) = profile("mysql-gate-build");
        assert!(matches!(
            mysql_init(&paths).unwrap(),
            DataInit::Build {
                stale_marker: false
            }
        ));
        assert!(mysql_init_pending(&paths));

        // A marker whose databases were removed is stale.
        fs::write(mysql_initialized_path(&paths), b"initialized\n").unwrap();
        assert!(matches!(
            mysql_init(&paths).unwrap(),
            DataInit::Build { stale_marker: true }
        ));
        assert!(mysql_init_pending(&paths));

        // The marker goes first, as `ensure_mysql_initialized` removes a stale one.
        fs::remove_file(mysql_initialized_path(&paths)).unwrap();
        fs::write(paths.mysql_data_dir().join("junk"), b"someone's data").unwrap();
        assert!(matches!(mysql_init(&paths).unwrap(), DataInit::Foreign));
        assert!(!mysql_init_pending(&paths));
    }

    #[test]
    fn postgresql_configs_render_the_exact_bytes() {
        let paths = fixture_paths();
        let conf = render_postgresql(&paths, 15432).unwrap();
        let fixed = "\
listen_addresses = '127.0.0.1'
port = 15432
unix_socket_directories = '\"/ck-fixture/Application Support/run\"'
unix_socket_permissions = 0700
hba_file = '/ck-fixture/Application Support/config/pg_hba.conf'
";
        let expected = format!(
            "# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts postgres with
# -D <data folder> -c config_file=<this file>, and passes the first five
# settings on its command line too, so ALTER SYSTEM cannot change them.

# Loopback TCP and a private socket folder only (D20). An empty
# unix_socket_directories means the folder's path was too long for a socket.
{fixed}
# The values initdb writes for a small machine.
max_connections = 100
shared_buffers = 128MB
dynamic_shared_memory_type = posix
max_wal_size = 1GB
min_wal_size = 80MB

# The log goes to standard error, which CK Dev writes to the service log.
logging_collector = off
log_destination = 'stderr'
log_timezone = 'UTC'

# The same on every machine: UTC and the C locale.
datestyle = 'iso, mdy'
timezone = 'UTC'
lc_messages = 'C'
lc_monetary = 'C'
lc_numeric = 'C'
lc_time = 'C'
default_text_search_config = 'pg_catalog.english'
"
        );
        assert_eq!(conf, expected);
        assert_eq!(
            render_postgresql_hba(false),
            "# Generated by CK Dev. Do not edit: this file is regenerated at every start.
# No password on the private socket and on 127.0.0.1, the only places the
# server listens. Set a password in CK Dev to have 127.0.0.1 ask for one.

# TYPE  DATABASE  USER  ADDRESS       METHOD
local   all       all                 trust
host    all       all   127.0.0.1/32  trust
"
        );
        assert_eq!(
            render_postgresql_hba(true),
            "# Generated by CK Dev. Do not edit: this file is regenerated at every start.
# No password on the private socket; 127.0.0.1 asks for the password set in
# CK Dev. The server listens nowhere else.

# TYPE  DATABASE  USER  ADDRESS       METHOD
local   all       all                 trust
host    all       all   127.0.0.1/32  scram-sha-256
"
        );

        if cfg!(unix) {
            let odd = Paths {
                data: PathBuf::from(r#"/ck/a'b"c\d,e"#),
                ..fixture_paths()
            };
            let conf = render_postgresql(&odd, 15432).unwrap();
            assert!(
                conf.contains(r#"unix_socket_directories = '"/ck/a''b""c\\d,e/run"'"#),
                "{conf}"
            );
            assert!(
                conf.contains(r#"hba_file = '/ck/a''b"c\\d,e/config/pg_hba.conf'"#),
                "{conf}"
            );
            let fixed = postgresql_fixed(&odd, 15432).unwrap();
            assert_eq!(
                fixed[2],
                (
                    "unix_socket_directories",
                    r#""/ck/a'b""c\d,e/run""#.to_owned()
                )
            );
        }
    }

    /// A socket path longer than the kernel takes renders TCP only, never a
    /// server that refuses to start; one byte shorter keeps the socket.
    #[test]
    fn a_socket_path_too_long_for_the_kernel_renders_tcp_only() {
        // `<data>/run/.s.PGSQL.15432` is the data path plus 21 bytes.
        let at = |length: usize| Paths {
            data: PathBuf::from(format!("/{}", "d".repeat(length - 1))),
            ..fixture_paths()
        };
        let longest = UNIX_SOCKET_PATH_MAX - "/run/.s.PGSQL.15432".len();
        let fits = postgresql_fixed(&at(longest), 15432).unwrap();
        assert_eq!(fits[2].0, "unix_socket_directories");
        assert!(fits[2].1.starts_with("\"/d"), "{:?}", fits[2]);
        let over = at(longest + 1);
        assert_eq!(
            postgresql_fixed(&over, 15432).unwrap()[2],
            ("unix_socket_directories", String::new())
        );
        assert!(
            render_postgresql(&over, 15432)
                .unwrap()
                .contains("\nunix_socket_directories = ''\n")
        );
        assert!(!postgresql_fixed(&over, 5432).unwrap()[2].1.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn postgresql_initializes_once_and_never_over_foreign_data() {
        use std::os::unix::fs::PermissionsExt;

        let _spawns = crate::test_support::spawn_guard();
        let (_root, paths) = profile("postgresql-init");
        let runtimes = installed("postgresql", &["18.7-20261230-01"]);
        let runtime = &runtimes[0];
        let bin = paths
            .runtime_dir(&runtime.name, &runtime.version)
            .join("bin");
        fs::create_dir_all(&bin).unwrap();
        let initdb = bin.join("initdb");
        let runs = bin.join("runs");
        let fake = |body: &str| {
            fs::write(
                &initdb,
                format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >>\"${{0%/*}}/runs\"\n{body}"),
            )
            .unwrap();
            fs::set_permissions(&initdb, fs::Permissions::from_mode(0o755)).unwrap();
        };
        fake("mkdir \"$2\" && printf '18\\n' >\"$2/PG_VERSION\"\n");
        let data = paths.postgresql_data_dir("18");
        let marker = postgresql_initialized_path(&paths, "18");
        let staging = paths.postgresql_dir().join(".18.initdb");

        // A choice left from an earlier cluster of this major is cleared.
        let password = PostgresqlSettings {
            password: true,
            major: Some("18".to_owned()),
        };
        let other = PostgresqlSettings {
            password: true,
            major: Some("17".to_owned()),
        };
        service_settings::save_postgresql(&paths, password.clone()).unwrap();
        ensure_postgresql_initialized(&paths, None).unwrap();
        assert!(!runs.exists(), "no PostgreSQL, nothing to build");
        assert!(service_settings::load_postgresql(&paths).unwrap().password);
        let installed = &runtimes;
        assert!(!postgresql_password(&paths, installed, &password).unwrap());
        service_settings::save_postgresql(&paths, other.clone()).unwrap();
        ensure_postgresql_initialized(&paths, Some(runtime)).unwrap();
        assert_eq!(service_settings::load_postgresql(&paths).unwrap(), other);
        fs::remove_dir_all(&data).unwrap();
        fs::remove_file(&marker).unwrap();
        fs::remove_file(&runs).unwrap();
        service_settings::save_postgresql(&paths, password.clone()).unwrap();
        ensure_postgresql_initialized(&paths, Some(runtime)).unwrap();
        assert!(!service_settings::load_postgresql(&paths).unwrap().password);
        assert_eq!(
            fs::read_to_string(&runs).unwrap(),
            format!(
                "-D {} -U postgres --auth=trust -E UTF8 --locale-provider=builtin \
                 --builtin-locale=C.UTF-8 --locale=C --no-instructions\n",
                staging.display()
            )
        );
        assert_eq!(fs::read(data.join("PG_VERSION")).unwrap(), b"18\n");
        assert!(marker.is_file());
        assert!(!staging.exists());

        // A flag saved before the major was stored counts for the built cluster.
        service_settings::save_postgresql(&paths, password.clone()).unwrap();
        ensure_postgresql_initialized(&paths, Some(runtime)).unwrap();
        assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
        assert!(service_settings::load_postgresql(&paths).unwrap().password);
        assert!(postgresql_password(&paths, installed, &password).unwrap());
        assert!(!postgresql_password(&paths, installed, &other).unwrap());
        let legacy = PostgresqlSettings {
            password: true,
            major: None,
        };
        assert!(postgresql_password(&paths, installed, &legacy).unwrap());
        assert!(!postgresql_password(&paths, &[], &password).unwrap());

        fs::remove_file(&marker).unwrap();
        let error = ensure_postgresql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(
            error.to_string().contains("never finished initializing"),
            "{error}"
        );
        assert_eq!(fs::read(data.join("PG_VERSION")).unwrap(), b"18\n");
        assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);

        fs::remove_dir_all(&data).unwrap();
        fs::create_dir(&data).unwrap();
        fs::write(&marker, b"initialized\n").unwrap();
        fake("mkdir \"$2\"; echo 'initdb: boom' >&2; exit 1\n");
        let error = ensure_postgresql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(error.to_string().contains("initdb: boom"), "{error}");
        assert!(!marker.exists());
        assert!(!staging.exists());
        assert!(data.is_dir());
        fake("mkdir \"$2\" && printf '18\\n' >\"$2/PG_VERSION\"\n");
        ensure_postgresql_initialized(&paths, Some(runtime)).unwrap();
        assert!(marker.is_file());
        assert_eq!(fs::read(data.join("PG_VERSION")).unwrap(), b"18\n");

        fs::remove_dir_all(&data).unwrap();
        fs::remove_file(&marker).unwrap();
        fake(
            "mkdir \"$2\" && printf '18\\n' >\"$2/PG_VERSION\" && \
             mkdir -p \"${2%/*}/18\" && printf 'theirs\\n' >\"${2%/*}/18/PG_VERSION\"\n",
        );
        let error = ensure_postgresql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(
            error.to_string().contains("never finished initializing"),
            "{error}"
        );
        assert!(!marker.exists());
        assert!(!staging.exists());
        assert_eq!(fs::read(data.join("PG_VERSION")).unwrap(), b"theirs\n");
        let error = ensure_postgresql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(
            error.to_string().contains("never finished initializing"),
            "{error}"
        );

        // A folder in the marker's place makes it impossible to remove.
        let failed = || Err(Error::Internal("move failed".into()));
        let error = take_back_marker(failed(), &marker).unwrap_err();
        assert_eq!(error.to_string(), "move failed");
        let stuck = paths.state_dir().join("stuck");
        fs::create_dir_all(&stuck).unwrap();
        let error = take_back_marker(failed(), &stuck).unwrap_err().to_string();
        assert!(
            error.starts_with("move failed; ") && error.contains("removed by hand"),
            "{error}"
        );
        take_back_marker(Ok(()), &stuck).unwrap();
        assert!(stuck.is_dir());

        fs::remove_dir_all(&data).unwrap();
        let elsewhere = paths.state_dir().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &data).unwrap();
        let runs_before = fs::read_to_string(&runs).unwrap().lines().count();
        let error = ensure_postgresql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(
            matches!(&error, Error::NotPrivate { path, .. } if *path == data),
            "{error}"
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(&runs).unwrap().lines().count(),
            runs_before
        );
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_bootstrap_rolls_the_datadir_back() {
        use std::os::unix::fs::PermissionsExt;

        let _spawns = crate::test_support::spawn_guard();
        let (_root, paths) = profile("mysql-bootstrap-fail");
        let runtimes = installed("mysql", &["8.4.13.1-ck1"]);
        generate(&paths, &runtimes, &[]).unwrap();
        let runtime = &runtimes[0];
        let bin = paths
            .runtime_dir(&runtime.name, &runtime.version)
            .join("bin");
        fs::create_dir_all(&bin).unwrap();
        // This fake server dies before its socket, as on a port conflict.
        let script = r#"#!/bin/sh
cnf=${1#--defaults-file=}
datadir=$(sed -n 's/^datadir = "\(.*\)"$/\1/p' "$cnf")
case "$*" in
  *--initialize-insecure*) mkdir -p "$datadir/mysql"; exit 0;;
  *) exit 3;;
esac
"#;
        fs::write(bin.join("mysqld"), script).unwrap();
        fs::set_permissions(bin.join("mysqld"), fs::Permissions::from_mode(0o755)).unwrap();

        let error = ensure_mysql_initialized(&paths, Some(runtime)).unwrap_err();
        assert!(error.to_string().contains("exited early"), "{error}");
        assert_eq!(
            fs::read_dir(paths.mysql_data_dir()).unwrap().count(),
            0,
            "the half-built datadir was rolled back"
        );
        assert!(!mysql_initialized_path(&paths).exists());
        assert!(
            mysql_init_pending(&paths),
            "the next start retries the whole cycle"
        );
    }

    #[test]
    fn config_paths_are_forward_slashed_and_quoted() {
        assert_eq!(
            ConfigPath::new(Path::new("/data/config")).unwrap().php(),
            r#""/data/config""#
        );
        let path = ConfigPath::new(Path::new(r"C:\Users\Dev\ck-dev")).unwrap();
        if cfg!(windows) {
            assert_eq!(path.php(), r#""C:/Users/Dev/ck-dev""#);
        } else {
            assert_eq!(path.php(), r#""C:\\Users\\Dev\\ck-dev""#);
        }
    }

    #[test]
    fn quoting_escapes_quotes_backslashes_and_dollars_per_format() {
        let path = ConfigPath(r#"/data/a"b\c$d'e"#.into());
        assert!(path.nginx().unwrap_err().to_string().contains('$'));
        assert_eq!(
            ConfigPath(r#"/data/a"b\c'e"#.into()).nginx().unwrap(),
            r#""/data/a\"b\\c'e""#
        );
        assert_eq!(path.php(), r#""/data/a\"b\\c\$d'e""#);
        assert_eq!(path.mysql(), r#""/data/a\"b\\c$d'e""#);
        assert_eq!(path.php_code(), r#"'/data/a"b\\c$d\'e'"#);
    }

    #[test]
    fn a_path_with_a_control_character_is_refused() {
        for control in ['\n', '\r', '\0', '\t'] {
            let text = format!("/data/a{control}b");
            let path = Path::new(&text);
            let result = ConfigPath::new(path);
            assert!(
                matches!(result, Err(Error::Internal(ref message)) if message.contains("control character")),
                "{control:?}: {result:?}"
            );
        }
        let path = Path::new("/data/a\nb");
        let data = ConfigPath::new(path).unwrap_err().to_string();
        let site = ConfigPath::site(path).unwrap_err().to_string();
        assert!(data.contains("the data folder path"), "{data}");
        assert!(site.contains("the site folder path"), "{site}");
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_path_is_refused() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"/data/\xFF"));
        let result = ConfigPath::new(path);
        assert!(
            matches!(result, Err(Error::Internal(ref message)) if message.contains("not valid UTF-8")),
            "{result:?}"
        );
        // A non-UTF-8 path cannot be built on Windows; the same `to_str` check covers it.
    }

    #[test]
    fn a_fixture_set_renders_the_exact_bytes() {
        let paths = fixture_paths();
        let installed = [
            installed("node", &["22.11.0"]),
            installed("php", &["8.5.13-ck1"]),
            installed("php", &["8.4.8"]),
        ]
        .concat();
        let php = php_lines(&paths, &installed).unwrap();
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();

        let expected: [(&str, &str); 7] = [
            (
                "/ck-fixture/Application Support/config/php-8.4.ini",
                "; Generated by CK Dev for PHP 8.4 (8.4.8). Do not edit: this
; file is regenerated from the installed runtimes at every start.

; One deterministic setting, so the machine's own zone does not leak in.
date.timezone = UTC

; The D24 relocation contract: nothing about the install location is baked
; into the PHP build, so the app passes these paths at run time. They come
; last, so a directive above never overrides them.
extension_dir = \"/ck-fixture/Application Support/runtimes/php/8.4.8/ext\"
openssl.cafile = \"/ck-fixture/Application Support/runtimes/php/8.4.8/etc/ssl/cert.pem\"
curl.cainfo = \"/ck-fixture/Application Support/runtimes/php/8.4.8/etc/ssl/cert.pem\"
include_path = \".\"
",
            ),
            (
                "/ck-fixture/Application Support/config/php-fpm.d/8.4.conf",
                "; Generated by CK Dev for PHP 8.4 (8.4.8). Do not edit: this
; file is regenerated from the installed runtimes at every start.
;
; The adapter starts php-fpm in the foreground, passing this file and the
; line's ini at run time (D24): php-fpm -p <prefix> -y <this file> -c <ini>
; -F. Every path below is absolute, so none depends on the prefix.

[global]
pid = \"/ck-fixture/Application Support/run/php-8-4.pid\"
error_log = \"/ck-fixture/Application Support/logs/services/php-8-4.log\"

[www]
; Loopback TCP only (D20): the manager's readiness probe connects here.
listen = 127.0.0.1:19084
listen.allowed_clients = 127.0.0.1
pm = dynamic
pm.max_children = 5
pm.start_servers = 2
pm.min_spare_servers = 1
pm.max_spare_servers = 3
; Worker stderr reaches the service log instead of /dev/null.
catch_workers_output = yes
",
            ),
            (
                "/ck-fixture/Application Support/config/php-8.5.ini",
                "; Generated by CK Dev for PHP 8.5 (8.5.13-ck1). Do not edit: this
; file is regenerated from the installed runtimes at every start.

; One deterministic setting, so the machine's own zone does not leak in.
date.timezone = UTC

; The D24 relocation contract: nothing about the install location is baked
; into the PHP build, so the app passes these paths at run time. They come
; last, so a directive above never overrides them.
extension_dir = \"/ck-fixture/Application Support/runtimes/php/8.5.13-ck1/ext\"
openssl.cafile = \"/ck-fixture/Application Support/runtimes/php/8.5.13-ck1/etc/ssl/cert.pem\"
curl.cainfo = \"/ck-fixture/Application Support/runtimes/php/8.5.13-ck1/etc/ssl/cert.pem\"
include_path = \".\"
",
            ),
            (
                "/ck-fixture/Application Support/config/php-fpm.d/8.5.conf",
                "; Generated by CK Dev for PHP 8.5 (8.5.13-ck1). Do not edit: this
; file is regenerated from the installed runtimes at every start.
;
; The adapter starts php-fpm in the foreground, passing this file and the
; line's ini at run time (D24): php-fpm -p <prefix> -y <this file> -c <ini>
; -F. Every path below is absolute, so none depends on the prefix.

[global]
pid = \"/ck-fixture/Application Support/run/php-8-5.pid\"
error_log = \"/ck-fixture/Application Support/logs/services/php-8-5.log\"

[www]
; Loopback TCP only (D20): the manager's readiness probe connects here.
listen = 127.0.0.1:19085
listen.allowed_clients = 127.0.0.1
pm = dynamic
pm.max_children = 5
pm.start_servers = 2
pm.min_spare_servers = 1
pm.max_spare_servers = 3
; Worker stderr reaches the service log instead of /dev/null.
catch_workers_output = yes
",
            ),
            (
                "/ck-fixture/Application Support/config/nginx.conf",
                r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts nginx with this file
# only.

worker_processes 1;
pid "/ck-fixture/Application Support/run/nginx.pid";
error_log "/ck-fixture/Application Support/logs/services/nginx.log";

events {
    worker_connections 256;
}

http {
    # The mime types phpMyAdmin's pages use, inlined so the file needs
    # nothing from the runtime's own folder.
    types {
        text/html html htm;
        text/css css;
        text/javascript js;
        application/json json;
        image/png png;
        image/jpeg jpg jpeg;
        image/gif gif;
        image/svg+xml svg svgz;
        image/x-icon ico;
        font/woff woff;
        font/woff2 woff2;
    }
    default_type application/octet-stream;

    access_log off;
    client_max_body_size 64m;
    # phpMyAdmin's imports run long.
    fastcgi_read_timeout 300s;

    # One upstream per installed PHP line, on its fixed port.
    upstream php_8_4 {
        server 127.0.0.1:19084;
    }
    upstream php_8_5 {
        server 127.0.0.1:19085;
    }

    # Any other name on the web port: the connection is closed, so an
    # unknown host never reaches phpMyAdmin or a site.
    server {
        listen 127.0.0.1:8900 default_server;
        server_name _;
        return 444;
    }

    server {
        listen 127.0.0.1:8900;
        server_name localhost 127.0.0.1;
        root "/ck-fixture/Application Support/web/phpmyadmin";
        index index.php index.html;

        # phpMyAdmin's own files must never be served.
        location ~* ^/config\.inc\.php$ {
            deny all;
        }
        # The scratch folder the generated config.inc.php names.
        location ~* ^/tmp(?:/|$) {
            deny all;
        }
        location ~* ^/(libraries|templates|vendor|setup)(?:/|$) {
            deny all;
        }
        location ~ /\. {
            deny all;
        }

        location / {
            try_files $uri/ =404;
        }

        # phpMyAdmin runs on the newest installed PHP line.
        location ~* \.php(?:/|$) {
            try_files $uri =404;
            fastcgi_pass php_8_5;
            fastcgi_param SCRIPT_FILENAME $request_filename;
            fastcgi_param QUERY_STRING $query_string;
            fastcgi_param REQUEST_METHOD $request_method;
            fastcgi_param CONTENT_TYPE $content_type;
            fastcgi_param CONTENT_LENGTH $content_length;
            fastcgi_param SCRIPT_NAME $fastcgi_script_name;
            fastcgi_param REQUEST_URI $request_uri;
            fastcgi_param DOCUMENT_URI $document_uri;
            fastcgi_param DOCUMENT_ROOT $document_root;
            fastcgi_param SERVER_PROTOCOL $server_protocol;
            fastcgi_param REQUEST_SCHEME $scheme;
            fastcgi_param HTTPS $https if_not_empty;
            fastcgi_param GATEWAY_INTERFACE CGI/1.1;
            fastcgi_param SERVER_SOFTWARE nginx/$nginx_version;
            fastcgi_param REMOTE_ADDR $remote_addr;
            fastcgi_param REMOTE_PORT $remote_port;
            fastcgi_param SERVER_ADDR $server_addr;
            fastcgi_param SERVER_PORT $server_port;
            fastcgi_param SERVER_NAME $server_name;
            fastcgi_param REDIRECT_STATUS 200;
        }

        # Deny alternate source extensions and script backups even if their
        # final extension would otherwise be served as a public asset.
        location ~* \.(?:php[0-9]*[st]?|phtml|phtm?|phar|inc)(?:[.~]|$) {
            return 404;
        }
        location ~* \.(?:css|gif|html?|ico|jpe?g|js|png|svgz?|webp|woff2?)$ {
            try_files $uri =404;
        }
    }
}
"#,
            ),
            (
                "/ck-fixture/Application Support/config/mysql.cnf",
                "# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts mysqld with
# --defaults-file=<this file>.

[client]
# No host: MySQL's tools take the local socket as root@localhost, which the
# one-time initialization creates with no password, so mysqladmin shutdown
# needs no credentials. Apps connect with -h 127.0.0.1, where the same
# initialization's root@127.0.0.1 answers (D20: loopback only), with no
# password unless the user set one; root@localhost never has one.
port = 13306
socket = \"/ck-fixture/Application Support/run/mysql.sock\"

[mysqld]
bind-address = 127.0.0.1
# MySQL 8's X protocol is off: nothing in CK Dev speaks it, and its own
# socket and port would let any local user in as root@localhost (D59). A
# MariaDB runtime, if one is ever shipped, needs this file changed.
mysqlx = OFF
port = 13306
# The datadir lives outside runtimes/, so upgrades and uninstalls never
# touch the databases.
datadir = \"/ck-fixture/Application Support/db/mysql\"
socket = \"/ck-fixture/Application Support/run/mysql.sock\"
pid-file = \"/ck-fixture/Application Support/run/mysql.pid\"
log-error = \"/ck-fixture/Application Support/logs/services/mysql.log\"
skip-name-resolve
",
            ),
            (
                "/ck-fixture/Application Support/config/phpmyadmin/config.inc.php",
                r#"<?php
// Generated by CK Dev. Do not edit: this file is regenerated from the
// installed runtimes at every start.

// phpMyAdmin's encryption key: random once per profile, stored in
// <data>/state/phpmyadmin-secret, and reused across regenerations.
$cfg['blowfish_secret'] = '000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f';
$i = 1;
// MySQL's private socket, where root@localhost never has a password; a
// password set for apps on 127.0.0.1 does not apply here.
$cfg['Servers'][$i]['auth_type'] = 'config';
$cfg['Servers'][$i]['host'] = 'localhost';
$cfg['Servers'][$i]['socket'] = '/ck-fixture/Application Support/run/mysql.sock';
$cfg['Servers'][$i]['user'] = 'root';
$cfg['Servers'][$i]['password'] = '';
$cfg['Servers'][$i]['AllowNoPassword'] = true;
// phpMyAdmin's scratch folder; Nginx refuses /tmp/.
$cfg['TempDir'] = '/ck-fixture/Application Support/web/phpmyadmin/tmp';
// No calls home: the app makes no unrequested network calls.
$cfg['VersionCheck'] = false;
$cfg['SendErrorReports'] = 'never';
// No configuration storage database is set up, so its notice is noise.
$cfg['PmaNoRelation_DisableWarning'] = true;
"#,
            ),
        ];
        assert_eq!(rendered.len(), expected.len());
        for ((path, contents), (want_path, want_contents)) in rendered.iter().zip(expected) {
            assert_eq!(path, Path::new(want_path));
            assert_eq!(contents, want_contents);
        }
    }

    #[test]
    fn a_data_path_with_spaces_is_quoted_in_every_generated_file() {
        let paths = fixture_paths();
        let php = php_lines(&paths, &installed("php", &["8.5.13-ck1"])).unwrap();
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();
        let by_path = |name: &str| {
            rendered
                .iter()
                .find(|(path, _)| path.ends_with(name))
                .map(|(_, contents)| contents)
                .unwrap_or_else(|| panic!("no generated file named {name}"))
        };

        let support = "/ck-fixture/Application Support/";
        assert!(by_path("php-8.5.ini").contains(&format!(
            "extension_dir = \"{support}runtimes/php/8.5.13-ck1/ext\""
        )));
        assert!(by_path("8.5.conf").contains(&format!("pid = \"{support}run/php-8-5.pid\"")));
        assert!(by_path("nginx.conf").contains(&format!("root \"{support}web/phpmyadmin\";")));
        assert!(by_path("mysql.cnf").contains(&format!("datadir = \"{support}db/mysql\"")));
        assert!(
            by_path("config.inc.php")
                .contains(&format!("$cfg['TempDir'] = '{support}web/phpmyadmin/tmp';"))
        );
    }

    #[test]
    fn each_line_serves_from_its_newest_patch_and_fixed_port() {
        let paths = fixture_paths();
        let installed = [
            installed("php", &["8.5.13-ck2"]),
            installed("php", &["8.5.12", "8.5.13-ck1", "8.5"]),
            installed("php", &["8.4.8", "8.0.30"]),
            installed("node", &["22.11.0"]),
        ]
        .concat();
        let php = php_lines(&paths, &installed).unwrap();
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();
        let by_path = |name: &str| {
            rendered
                .iter()
                .find(|(path, _)| path.ends_with(name))
                .map(|(_, contents)| contents)
                .unwrap_or_else(|| panic!("no generated file named {name}"))
        };

        assert_eq!(
            php.iter()
                .map(|line| line.line.as_str())
                .collect::<Vec<_>>(),
            ["8.0", "8.4", "8.5"]
        );
        let ini = by_path("php-8.5.ini");
        assert!(ini.contains(
            "extension_dir = \"/ck-fixture/Application Support/runtimes/php/8.5.13-ck2/ext\""
        ));
        assert!(!ini.contains("8.5.13-ck1"));

        for (line, port) in [("8.0", 19_080), ("8.4", 19_084), ("8.5", 19_085)] {
            let conf = by_path(&format!("{line}.conf"));
            assert!(
                conf.contains(&format!("listen = 127.0.0.1:{port}")),
                "{line} does not listen on {port}"
            );
        }

        let nginx = by_path("nginx.conf");
        for (line, port) in [("8.0", 19_080), ("8.4", 19_084), ("8.5", 19_085)] {
            let name = upstream_name(line);
            let server = format!("server 127.0.0.1:{port};");
            assert!(
                nginx.contains(&format!("upstream {name} {{\n        {server}")),
                "no upstream for {line}"
            );
        }
        assert!(nginx.contains("fastcgi_pass php_8_5;"));
        assert!(nginx.contains(&format!("listen 127.0.0.1:{};", ports::WEB)));
        let mysql = by_path("mysql.cnf");
        assert!(mysql.contains(&format!("port = {}", ports::MYSQL)));
        let phpmyadmin = by_path("config.inc.php");
        let socket = ConfigPath::new(&paths.run_dir().join("mysql.sock"))
            .unwrap()
            .php_code();
        assert!(
            phpmyadmin.contains("['host'] = 'localhost';"),
            "{phpmyadmin}"
        );
        assert!(
            phpmyadmin.contains(&format!("['socket'] = {socket};")),
            "{phpmyadmin}"
        );
        for (_, contents) in &rendered {
            assert!(!contents.contains("0.0.0.0"), "{}", contents);
            assert!(!contents.contains("listen [::"), "{}", contents);
        }
    }

    #[test]
    fn a_profile_without_php_serves_static_files_only() {
        let paths = fixture_paths();
        let php = php_lines(&paths, &installed("node", &["22.11.0"])).unwrap();
        assert!(php.is_empty());
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();
        let (_, nginx) = rendered
            .iter()
            .find(|(path, _)| path.ends_with("nginx.conf"))
            .unwrap();
        assert!(nginx.contains("listen 127.0.0.1:8900;"));
        assert!(!nginx.contains("upstream php_"));
        assert!(!nginx.contains("fastcgi_pass"));
        assert!(nginx.contains(r"location ~* \.php(?:/|$) {"));
        assert!(nginx.contains("# No PHP line is installed yet, so there is no upstream."));
        assert_eq!(rendered.len(), 3);
    }

    #[test]
    fn sites_render_one_server_block_each() {
        let paths = fixture_paths();
        let installed = installed("php", &["8.5.13-ck1", "8.4.8"]);
        let php = php_lines(&paths, &installed).unwrap();
        let sites = vec![
            site("zulu", "/ck-fixture/projects/zulu", "8.5", false),
            Site {
                web_dir: "public".to_owned(),
                ..site("alpha", "/ck-fixture/projects/alpha", "8.4", true)
            },
            // 8.2 has a fixed FPM port but is not installed here.
            site("legacy", "/ck-fixture/projects/legacy", "8.2", true),
        ];
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();
        let (_, nginx) = rendered
            .iter()
            .find(|(path, _)| path.ends_with("nginx.conf"))
            .unwrap();

        let alpha = nginx.find("server_name alpha.test;").unwrap();
        let legacy = nginx.find("server_name legacy.test;").unwrap();
        let zulu = nginx.find("server_name zulu.test;").unwrap();
        assert!(alpha < legacy);
        assert!(legacy < zulu);

        // phpMyAdmin also uses 8.5, so that upstream appears twice.
        assert!(nginx.contains(r#"root "/ck-fixture/projects/alpha/public";"#));
        assert_eq!(nginx.matches("fastcgi_pass php_8_5;").count(), 2);
        assert_eq!(nginx.matches("fastcgi_pass php_8_4;").count(), 1);

        assert_eq!(
            nginx
                .matches("try_files $uri $uri/ /index.php?$query_string;")
                .count(),
            1
        );
        assert_eq!(
            nginx
                .matches("error_page 404 = @php_extensionless;")
                .count(),
            1
        );
        assert_eq!(nginx.matches("rewrite ^(.*[^/])$ $1.php last;").count(), 1);

        for (slug, preset) in [("alpha", "front_controller"), ("zulu", "clean_urls")] {
            let start = nginx.find(&format!("    # Site {slug}:")).unwrap();
            let block = &nginx[start..start + nginx[start..].find("\n    }\n").unwrap()];
            let php = block.find("fastcgi_pass").unwrap();
            let deny = block.find("location ~* \\.(?:php[0-9]*[st]?").unwrap();
            let rules = block
                .find(&format!("# URL rewrite ({preset}), set in CK Dev\n"))
                .unwrap();
            let location = block.find("        location / {\n").unwrap();
            assert!(php < deny && deny < rules && rules < location, "{block}");
        }

        assert_eq!(nginx.matches("location ~ /\\.").count(), 3);

        let legacy_block = nginx.find("    # Site legacy:").unwrap();
        let zulu_block = nginx.find("    # Site zulu:").unwrap();
        let stub = &nginx[legacy_block..zulu_block];
        assert!(stub.contains("return 503;"), "{stub}");
        assert!(stub.contains("every path answers 503"), "{stub}");
        assert!(!stub.contains("fastcgi_pass"), "{stub}");

        let logs = "/ck-fixture/Application Support/logs/sites";
        for slug in ["alpha", "legacy", "zulu"] {
            assert_eq!(
                nginx
                    .matches(&format!("access_log \"{logs}/{slug}.access.log\";"))
                    .count(),
                1,
                "{slug}"
            );
            assert_eq!(
                nginx
                    .matches(&format!("error_log \"{logs}/{slug}.error.log\";"))
                    .count(),
                1,
                "{slug}"
            );
        }
        assert!(stub.contains("legacy.access.log"), "{stub}");
        assert_eq!(nginx.matches("access_log off;").count(), 1);
    }

    #[test]
    fn custom_rules_and_no_rewrite_render_in_the_site_block() {
        let (_root, paths) = profile("config-rewrite");
        let installed = installed("php", &["8.5.13-ck1"]);
        let sites = vec![
            Site {
                rewrite: Rewrite::Custom {
                    rules: "location = /ping {\n    return 204;\n}\n\nindex main.php;".to_owned(),
                },
                ..site("alpha", "/ck-fixture/projects/alpha", "8.5", false)
            },
            Site {
                rewrite: Rewrite::None,
                ..site("zulu", "/ck-fixture/projects/zulu", "8.5", false)
            },
        ];
        // The folders do not exist; `render` is told they are there.
        let php = php_lines(&paths, &installed).unwrap();
        let nginx = render_nginx(
            &paths,
            &php,
            &NginxSettings::default(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();

        assert!(
            nginx.contains(
                "        # URL rewrite (custom), set in CK Dev\n        location = /ping {\n            return 204;\n        }\n\n        index main.php;\n    }\n"
            ),
            "{nginx}"
        );
        assert!(
            nginx.contains("        # URL rewrite (none), set in CK Dev\n    }\n"),
            "{nginx}"
        );
        assert!(!nginx.contains("@php_extensionless"), "{nginx}");

        generate(&paths, &installed, &sites).unwrap();
        assert_eq!(
            fs::read_to_string(nginx_conf_path(&paths)).unwrap(),
            render_nginx_marked(&paths, &installed, &sites)
                .unwrap()
                .text
        );

        let mut sites = sites;
        sites[0].rewrite = Rewrite::Custom {
            rules: "add_header X-Note \"one\ntwo\n  three\";\nreturn 204;\n".to_owned(),
        };
        let conf = render_nginx_parts(
            &paths,
            &php,
            &NginxSettings::default(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();
        assert!(
            conf.text.contains(
                "        add_header X-Note \"one\ntwo\n  three\";\n        return 204;\n    }\n"
            ),
            "{}",
            conf.text
        );
        let lines: Vec<&str> = conf.text.lines().collect();
        let [(slug, span)] = conf.custom_rules.as_slice() else {
            panic!("{:?}", conf.custom_rules);
        };
        assert_eq!(slug, "alpha");
        assert_eq!(
            lines[span.start - 1..span.end - 1],
            [
                "        add_header X-Note \"one",
                "two",
                "  three\";",
                "        return 204;",
            ]
        );
    }

    #[test]
    fn generated_site_logs_name_an_existing_folder_and_rotate_when_full() {
        let (_root, paths) = profile("config-site-logs");
        fs::remove_dir(paths.site_logs_dir()).unwrap();
        let full = paths.site_access_log("alpha");
        let installed = installed("php", &["8.5.13-ck1"]);
        let sites = vec![site("alpha", "/ck-fixture/projects/alpha", "8.5", false)];
        generate(&paths, &installed, &sites).unwrap();
        layout::check_private_dir(&paths.site_logs_dir()).unwrap();

        let nginx = fs::read_to_string(nginx_conf_path(&paths)).unwrap();
        let named: Vec<PathBuf> = nginx
            .lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with("access_log \"") || line.starts_with("error_log \""))
            .map(|line| {
                let quoted = &line[line.find('"').unwrap() + 1..line.rfind('"').unwrap()];
                assert!(!quoted.contains('\\'), "{quoted}");
                PathBuf::from(quoted)
            })
            .collect();
        assert_eq!(named.len(), 3, "{nginx}");
        assert!(named.contains(&full));
        for path in &named {
            assert!(path.parent().unwrap().is_dir(), "{}", path.display());
        }

        fs::File::create(&full)
            .unwrap()
            .set_len(layout::LOG_ROTATE_BYTES)
            .unwrap();
        generate(&paths, &installed, &sites).unwrap();
        let mut rotated = full.clone().into_os_string();
        rotated.push(".1");
        assert!(!full.exists());
        assert_eq!(
            fs::metadata(rotated).unwrap().len(),
            layout::LOG_ROTATE_BYTES
        );
    }

    #[test]
    fn a_site_root_with_spaces_and_quotes_is_escaped() {
        let paths = fixture_paths();
        let php = php_lines(&paths, &installed("php", &["8.5.13-ck1"])).unwrap();
        let sites = vec![site("quoted", "/ck-fixture/my app\"site\"", "8.5", false)];
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();
        let (_, nginx) = rendered
            .iter()
            .find(|(path, _)| path.ends_with("nginx.conf"))
            .unwrap();
        assert!(
            nginx.contains(r#"root "/ck-fixture/my app\"site\"";"#),
            "{nginx}"
        );
    }

    #[test]
    fn a_missing_folder_answers_503_and_the_others_still_serve() {
        let (root, paths) = profile("config-missing");
        let here = root.path().join("projects").join("here");
        fs::create_dir_all(&here).unwrap();
        layout::ensure_private_dir(&paths.ca_dir()).unwrap();
        layout::ensure_private_dir(&paths.ca_dir().join("sites")).unwrap();
        fs::write(paths.site_cert_file("gone"), b"cert").unwrap();
        fs::write(paths.site_key_file("gone"), b"key").unwrap();
        let installed = installed("php", &["8.5.13-ck1"]);
        let sites = vec![
            site("here", here.to_str().unwrap(), "8.5", false),
            Site {
                web_dir: "public".to_owned(),
                ..site("gone", here.to_str().unwrap(), "8.5", false)
            },
        ];

        generate(&paths, &installed, &sites).unwrap();

        let nginx = fs::read_to_string(nginx_conf_path(&paths)).unwrap();
        let gone = &nginx
            [nginx.find("    # Site gone:").unwrap()..nginx.find("    # Site here:").unwrap()];
        let stub = format!("return 503 \"{FOLDER_STUB}\";");
        assert_eq!(gone.matches(&stub).count(), 2, "{gone}");
        assert_eq!(
            gone.matches("default_type text/plain;").count(),
            2,
            "{gone}"
        );
        assert!(!gone.contains("fastcgi_pass"), "{gone}");
        let here_block = &nginx[nginx.find("    # Site here:").unwrap()..];
        assert!(here_block.contains("fastcgi_pass php_8_5;"), "{here_block}");
        assert!(!here_block.contains(FOLDER_STUB), "{here_block}");
    }

    #[cfg(unix)]
    #[test]
    fn a_site_that_breaks_a_folder_rule_answers_503_and_its_path_is_never_written() {
        let (root, paths) = profile("config-refused");
        let here = root.path().join("projects").join("here");
        let dollar = root.path().join("projects").join("my$app");
        let elsewhere = root.path().join("elsewhere");
        for folder in [&here, &dollar, &elsewhere] {
            fs::create_dir_all(folder).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, here.join("linked")).unwrap();
        let planted = paths.data.join("planted");
        fs::create_dir_all(&planted).unwrap();
        let installed = installed("php", &["8.5.13-ck1"]);
        let sites = vec![
            site("here", here.to_str().unwrap(), "8.5", false),
            site("dollar", dollar.to_str().unwrap(), "8.5", false),
            Site {
                web_dir: "linked".to_owned(),
                ..site("linked", here.to_str().unwrap(), "8.5", false)
            },
            site("planted", planted.to_str().unwrap(), "8.5", false),
        ];

        generate(&paths, &installed, &sites).unwrap();

        let nginx = fs::read_to_string(nginx_conf_path(&paths)).unwrap();
        assert!(!nginx.contains("my$app"), "{nginx}");
        assert!(!nginx.contains("my\\$app"), "{nginx}");
        assert!(!nginx.contains("elsewhere"), "{nginx}");
        assert!(!nginx.contains(planted.to_str().unwrap()), "{nginx}");
        for slug in ["dollar", "linked", "planted"] {
            let start = nginx.find(&format!("    # Site {slug}:")).unwrap();
            let block = &nginx[start..start + nginx[start..].find("\n    }\n").unwrap()];
            assert!(
                block.contains(&format!("return 503 \"{FOLDER_STUB}\";")),
                "{block}"
            );
            assert!(!block.contains("root "), "{block}");
            assert!(!block.contains("fastcgi_pass"), "{block}");
        }
        let here_block = &nginx[nginx.find("    # Site here:").unwrap()..];
        assert!(here_block.contains("fastcgi_pass php_8_5;"), "{here_block}");
    }

    #[test]
    fn a_data_folder_with_a_dollar_is_refused() {
        let root = TempDir::new("config-dollar");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("da$ta"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();

        let err = generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]).unwrap_err();

        assert!(err.to_string().contains('$'), "{err}");
        assert!(!nginx_conf_path(&paths).exists());
    }

    #[test]
    fn unknown_hosts_get_the_default_servers() {
        let paths = fixture_paths();
        let php = php_lines(&paths, &installed("php", &["8.5.13-ck1"])).unwrap();
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();
        let (_, nginx) = rendered
            .iter()
            .find(|(path, _)| path.ends_with("nginx.conf"))
            .unwrap();
        assert_eq!(
            nginx
                .matches("listen 127.0.0.1:8900 default_server;")
                .count(),
            1,
            "{nginx}"
        );
        assert!(nginx.contains("return 444;"), "{nginx}");
        assert!(
            nginx.contains("server_name localhost 127.0.0.1;"),
            "{nginx}"
        );
        assert!(
            !nginx.contains("8443"),
            "no HTTPS block, no HTTPS port: {nginx}"
        );
    }

    fn site(slug: &str, root: &str, line: &str, front_controller: bool) -> Site {
        Site {
            slug: slug.to_owned(),
            root: PathBuf::from(root),
            php_line: line.to_owned(),
            rewrite: if front_controller {
                Rewrite::FrontController
            } else {
                Rewrite::CleanUrls
            },
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        }
    }

    #[test]
    fn a_site_with_a_certificate_answers_over_https_too() {
        let dir = TempDir::new("config-certs");
        let paths = Paths {
            home: dir.path().join("home"),
            data: dir.path().join("data"),
            profile: Profile::Standard,
        };
        layout::ensure_private_dir(&paths.data).unwrap();
        layout::ensure_private_dir(&paths.ca_dir()).unwrap();
        layout::ensure_private_dir(&paths.ca_dir().join("sites")).unwrap();
        for slug in ["myapp", "legacy", "plain"] {
            std::fs::write(paths.site_cert_file(slug), b"cert").unwrap();
            std::fs::write(paths.site_key_file(slug), b"key").unwrap();
        }
        let php = php_lines(&paths, &installed("php", &["8.5.13-ck1"])).unwrap();
        let sites = vec![
            site("myapp", "/ck-fixture/projects/myapp", "8.5", false),
            site("zulu", "/ck-fixture/projects/zulu", "8.5", false),
            // HTTPS off, although its old pair is on disk.
            Site {
                https: false,
                ..site("plain", "/ck-fixture/projects/plain", "8.5", false)
            },
            site("legacy", "/ck-fixture/projects/legacy", "8.2", false),
        ];
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();
        let (_, nginx) = rendered
            .iter()
            .find(|(path, _)| path.ends_with("nginx.conf"))
            .unwrap();

        assert_eq!(nginx.matches("server_name myapp.test;").count(), 2);
        assert_eq!(nginx.matches("server_name zulu.test;").count(), 1);
        assert_eq!(nginx.matches("server_name plain.test;").count(), 1);
        assert_eq!(nginx.matches("server_name legacy.test;").count(), 2);
        assert_eq!(nginx.matches("listen 127.0.0.1:8443 ssl;").count(), 2);
        assert_eq!(
            nginx
                .matches("listen 127.0.0.1:8443 ssl default_server;")
                .count(),
            1
        );
        assert_eq!(nginx.matches("ssl_reject_handshake on;").count(), 1);

        let cert = ConfigPath::new(&paths.site_cert_file("myapp"))
            .unwrap()
            .nginx()
            .unwrap();
        let key = ConfigPath::new(&paths.site_key_file("myapp"))
            .unwrap()
            .nginx()
            .unwrap();
        assert!(nginx.contains(&format!("ssl_certificate {cert};")));
        assert!(nginx.contains(&format!("ssl_certificate_key {key};")));

        assert_eq!(nginx.matches("fastcgi_pass php_8_5;").count(), 5);
        assert_eq!(nginx.matches("return 503;").count(), 2);

        let access = ConfigPath::new(&paths.site_access_log("myapp"))
            .unwrap()
            .nginx()
            .unwrap();
        assert_eq!(nginx.matches(&format!("access_log {access};")).count(), 2);
    }

    #[test]
    fn an_installed_phpmyadmin_is_served_with_its_config_on_localhost_only() {
        let (root, paths) = profile("config-phpmyadmin");
        let php = installed("php", &["8.5.13-ck1"]);
        // A real folder, so the site renders its own PHP location.
        let alpha = root.path().join("alpha");
        fs::create_dir_all(&alpha).unwrap();
        let sites = [site("alpha", alpha.to_str().unwrap(), "8.5", false)];
        let nginx = |installed: &[InstalledRuntime]| {
            generate(&paths, installed, &sites).unwrap();
            fs::read_to_string(nginx_conf_path(&paths)).unwrap()
        };
        let plain = nginx(&php);
        let served = nginx(&[php.clone(), installed("phpmyadmin", &["5.2.3-ck1"])].concat());

        let quoted = |path: &Path| ConfigPath::new(path).unwrap().nginx().unwrap();
        let folder = paths.runtime_dir(
            &RuntimeName::new("phpmyadmin").unwrap(),
            &RuntimeVersion::new("5.2.3-ck1").unwrap(),
        );
        let param = format!(
            "            fastcgi_param CK_PMA_CONFIG {};\n",
            quoted(&phpmyadmin_config_path(&paths))
        );
        assert_eq!(
            served.matches("fastcgi_pass php_8_5;").count(),
            2,
            "{served}"
        );
        assert_eq!(served.matches("CK_PMA_CONFIG").count(), 1, "{served}");
        let start = served.find("server_name localhost 127.0.0.1;").unwrap();
        let end = start + served[start..].find("\n    }\n").unwrap();
        assert!(served[start..end].contains(&param), "{served}");
        // The localhost server comes first, so the first PHP location is phpMyAdmin's.
        let last_param = "            fastcgi_param REDIRECT_STATUS 200;\n";
        let expected = plain
            .replacen(
                &format!("root {};", quoted(&phpmyadmin_web_dir(&paths))),
                &format!("root {};", quoted(&folder)),
                1,
            )
            .replacen(
                "(libraries|templates|vendor|setup)",
                "(libraries|templates|vendor|setup|examples|sql)",
                1,
            )
            .replacen(last_param, &format!("{last_param}{param}"), 1);
        assert_eq!(served, expected);
    }

    #[cfg(unix)]
    #[test]
    fn an_installed_adminer_gets_its_own_server_block_and_pool() {
        let root = TempDir::new_short();
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let alpha = root.path().join("alpha");
        fs::create_dir_all(&alpha).unwrap();
        let sites = [site("alpha", alpha.to_str().unwrap(), "7.4", false)];
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        let files = |installed: &[InstalledRuntime]| {
            generate(&paths, installed, &sites).unwrap();
            (
                read(nginx_conf_path(&paths)),
                read(php_fpm_conf_path(&paths, "8.5")),
                read(php_fpm_conf_path(&paths, "7.4")),
            )
        };
        let stack = [
            installed("php", &["7.4.33-ck1", "8.5.14-20261230-01"]),
            installed("postgresql", &["18.7-20261230-01"]),
            installed("valkey", &["9.2.2-ck1"]),
        ]
        .concat();
        let adminer = installed("adminer", &["6.3.4-20261231-01"]);
        let (plain_nginx, plain_85, plain_74) = files(&stack);
        let (nginx, fpm_85, fpm_74) = files(&[stack.clone(), adminer.clone()].concat());

        let folder = paths.runtime_dir(
            &RuntimeName::new("adminer").unwrap(),
            &RuntimeVersion::new("6.3.4-20261231-01").unwrap(),
        );
        let data = paths.data.to_str().unwrap();
        let folder = folder.to_str().unwrap();
        let block = format!(
            r#"    # Adminer, on PHP 8.5: its own name only, never the default server.
    server {{
        listen 127.0.0.1:8900;
        server_name adminer.localhost;
        root "{folder}/adminer";

        location ^~ /static/ {{
            try_files $uri =404;
        }}
        # Every other request runs CK Dev's entry, whatever the URI names.
        location / {{
            fastcgi_pass "unix:{data}/run/php-adminer.sock";
            fastcgi_param SCRIPT_FILENAME "{folder}/index.php";
            fastcgi_param QUERY_STRING $query_string;
            fastcgi_param REQUEST_METHOD $request_method;
            fastcgi_param CONTENT_TYPE $content_type;
            fastcgi_param CONTENT_LENGTH $content_length;
            fastcgi_param SCRIPT_NAME /index.php;
            fastcgi_param REQUEST_URI $request_uri;
            fastcgi_param DOCUMENT_URI $document_uri;
            fastcgi_param DOCUMENT_ROOT $document_root;
            fastcgi_param SERVER_PROTOCOL $server_protocol;
            fastcgi_param REQUEST_SCHEME $scheme;
            fastcgi_param HTTPS $https if_not_empty;
            fastcgi_param GATEWAY_INTERFACE CGI/1.1;
            fastcgi_param SERVER_SOFTWARE nginx/$nginx_version;
            fastcgi_param REMOTE_ADDR $remote_addr;
            fastcgi_param REMOTE_PORT $remote_port;
            fastcgi_param SERVER_ADDR $server_addr;
            fastcgi_param SERVER_PORT $server_port;
            fastcgi_param SERVER_NAME $server_name;
            fastcgi_param REDIRECT_STATUS 200;
            fastcgi_param CK_ADMINER_PG_PORT 15432;
            fastcgi_param CK_ADMINER_PG_PASSWORD off;
            fastcgi_param CK_ADMINER_REDIS_PORT 16379;
        }}
    }}
"#
        );
        let first_site = "    # Site alpha: served on PHP 7.4.\n";
        assert!(plain_nginx.contains(first_site), "{plain_nginx}");
        assert_eq!(
            nginx,
            plain_nginx.replacen(first_site, &format!("{block}{first_site}"), 1)
        );
        let pool = format!(
            r#"
[adminer]
; Adminer alone (build/adminer): only Nginx reaches this private socket.
listen = "{data}/run/php-adminer.sock"
listen.mode = 0600
pm = ondemand
pm.max_children = 4
pm.process_idle_timeout = 60s
php_admin_value[session.save_path] = "{data}/web/adminer/sessions"
php_admin_value[upload_tmp_dir] = "{data}/web/adminer/tmp"
php_admin_value[sys_temp_dir] = "{data}/web/adminer/tmp"
catch_workers_output = yes
"#
        );
        assert_eq!(fpm_85, format!("{plain_85}{pool}"));
        assert_eq!(fpm_74, plain_74);
        for dir in [
            adminer_web_dir(&paths),
            adminer_sessions_dir(&paths),
            adminer_tmp_dir(&paths),
        ] {
            layout::check_private_dir(&dir).unwrap();
        }

        let password = PostgresqlSettings {
            password: true,
            major: Some("18".to_owned()),
        };
        crate::service_settings::save_postgresql(&paths, password).unwrap();
        // Not before the cluster is built: its `postgres` has no password.
        let (unbuilt, ..) = files(&[stack.clone(), adminer.clone()].concat());
        assert_eq!(unbuilt, nginx);
        assert_eq!(
            fs::read_to_string(postgresql_hba_path(&paths)).unwrap(),
            render_postgresql_hba(false)
        );
        fs::create_dir_all(paths.postgresql_data_dir("18")).unwrap();
        fs::write(paths.postgresql_data_dir("18").join("PG_VERSION"), "18\n").unwrap();
        fs::write(postgresql_initialized_path(&paths, "18"), "initialized\n").unwrap();
        let (with_password, ..) = files(&[stack.clone(), adminer.clone()].concat());
        assert_eq!(
            with_password,
            nginx.replace("CK_ADMINER_PG_PASSWORD off;", "CK_ADMINER_PG_PASSWORD on;")
        );
        assert_eq!(
            fs::read_to_string(postgresql_hba_path(&paths)).unwrap(),
            render_postgresql_hba(true)
        );
        let php = installed("php", &["7.4.33-ck1", "8.5.14-20261230-01"]);
        let (alone, ..) = files(&[php.clone(), adminer.clone()].concat());
        assert!(alone.contains("server_name adminer.localhost;"), "{alone}");
        assert!(!alone.contains("CK_ADMINER_"), "{alone}");

        let old = installed("php", &["7.4.33-ck1"]);
        let (plain_nginx, _, plain_74) = files(&old);
        let (nginx, _, fpm_74) = files(&[old, adminer].concat());
        assert_eq!((nginx, fpm_74), (plain_nginx, plain_74));
    }

    #[test]
    fn generation_is_idempotent() {
        let (_root, paths) = profile("config-idempotent");
        let installed = installed("php", &["8.5.13-ck1"]);
        generate(&paths, &installed, &[]).unwrap();
        let before = tree(&paths.config_dir());

        generate(&paths, &installed, &[]).unwrap();
        let after = tree(&paths.config_dir());
        assert_eq!(before, after);
        layout::check_private_dir(&phpmyadmin_tmp_dir(&paths)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn generated_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (_root, paths) = profile("config-private");
        generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]).unwrap();
        for file in [
            paths.config_dir().join("php-8.5.ini"),
            paths.config_dir().join("nginx.conf"),
            paths.config_dir().join("phpmyadmin").join("config.inc.php"),
            paths.phpmyadmin_secret_file(),
        ] {
            let mode = fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600, "{}", file.display());
        }
    }

    #[test]
    fn a_planted_phpmyadmin_secret_is_reused() {
        let (_root, paths) = profile("config-secret");
        // A stored key is never replaced, so users stay logged in.
        let planted = test_secret();
        layout::write_atomic(&paths.phpmyadmin_secret_file(), &planted).unwrap();

        generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]).unwrap();
        let config =
            fs::read_to_string(paths.config_dir().join("phpmyadmin").join("config.inc.php"))
                .unwrap();
        assert!(config.contains(&format!("$cfg['blowfish_secret'] = '{}';", hex(&planted))));
        assert_eq!(fs::read(paths.phpmyadmin_secret_file()).unwrap(), planted);
    }

    #[test]
    fn a_fresh_profile_gets_a_random_phpmyadmin_secret() {
        let (_root, paths) = profile("config-secret-fresh");
        generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]).unwrap();
        let secret = fs::read(paths.phpmyadmin_secret_file()).unwrap();
        assert_eq!(secret.len(), 32);
        let config =
            fs::read_to_string(paths.config_dir().join("phpmyadmin").join("config.inc.php"))
                .unwrap();
        assert!(config.contains(&format!("$cfg['blowfish_secret'] = '{}';", hex(&secret))));

        let (_root2, other_paths) = profile("config-secret-fresh-2");
        generate(&other_paths, &installed("php", &["8.5.13-ck1"]), &[]).unwrap();
        let other = fs::read(other_paths.phpmyadmin_secret_file()).unwrap();
        assert_ne!(secret, other);
    }

    #[test]
    fn a_corrupt_phpmyadmin_secret_is_refused() {
        let (_root, paths) = profile("config-secret-bad");
        layout::write_atomic(&paths.phpmyadmin_secret_file(), b"too short").unwrap();
        let result = generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]);
        assert!(
            matches!(result, Err(Error::Internal(ref message)) if message.contains("phpmyadmin-secret")),
            "{result:?}"
        );
        assert!(!paths.config_dir().join("nginx.conf").exists());
        assert_eq!(
            fs::read(paths.phpmyadmin_secret_file()).unwrap(),
            b"too short"
        );
    }

    #[test]
    fn a_failed_config_write_leaves_no_partial_file() {
        let (_root, paths) = profile("config-write-fail");
        // A folder in place of nginx.conf makes the atomic write fail.
        fs::create_dir(paths.config_dir().join("nginx.conf")).unwrap();

        let result = generate(&paths, &installed("php", &["8.5.13-ck1"]), &[]);
        assert!(result.is_err(), "{result:?}");
        for (path, _) in tree(&paths.config_dir()) {
            assert!(
                !path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with(".nginx.conf"),
                "{path:?}"
            );
        }
        assert!(
            fs::read_to_string(paths.config_dir().join("php-8.5.ini"))
                .unwrap()
                .ends_with("include_path = \".\"\n")
        );
        assert!(
            paths
                .config_dir()
                .join("php-fpm.d")
                .join("8.5.conf")
                .exists()
        );
    }

    fn php_build(paths: &Paths, version: &str, manifest: Option<&[u8]>, so: &[&str]) -> PathBuf {
        let root = paths.runtime_dir(
            &RuntimeName::new("php").unwrap(),
            &RuntimeVersion::new(version).unwrap(),
        );
        fs::create_dir_all(root.join("ext")).unwrap();
        if let Some(manifest) = manifest {
            fs::write(root.join("ck-runtime.json"), manifest).unwrap();
        }
        for name in so {
            fs::write(root.join("ext").join(format!("{name}.so")), b"inert").unwrap();
        }
        root
    }

    fn load_lines(ini: &str) -> Vec<&str> {
        ini.lines()
            .filter(|line| line.starts_with("extension=") || line.starts_with("zend_extension="))
            .collect()
    }

    #[test]
    fn the_default_extensions_of_the_build_manifest_are_loaded_sorted() {
        let (_root, paths) = profile("config-ext-default");
        let manifest = br#"{
            "schema": 1,
            "extensions": {
                "builtin": ["pdo", "mysqlnd"],
                "default": ["sodium", "opcache", "curl", "pdo_mysql", "curl", "Bad-Name", "../x", "intl"],
                "optional": ["soap"]
            }
        }"#;
        let root = php_build(
            &paths,
            "8.4.8",
            Some(manifest),
            &["curl", "opcache", "pdo_mysql", "sodium", "soap"],
        );
        let php = php_lines_configured(&paths, &installed("php", &["8.4.8"])).unwrap();
        let ini = render_php_ini(&paths, &php[0]).unwrap();

        let opcache = ConfigPath::new(&root.join("ext").join("opcache.so"))
            .unwrap()
            .php();
        assert_eq!(
            load_lines(&ini),
            [
                "extension=curl".to_owned(),
                format!("zend_extension={opcache}"),
                "extension=pdo_mysql".to_owned(),
                "extension=sodium".to_owned(),
            ]
        );
        let notes = php[0].extensions.notes.join("\n");
        for skipped in ["intl", "Bad-Name", "../x"] {
            assert!(notes.contains(skipped), "{skipped}: {notes}");
        }
    }

    #[test]
    fn a_missing_or_unusable_manifest_loads_no_extension_and_never_fails() {
        let (_root, paths) = profile("config-ext-none");
        let mut too_big = br#"{"extensions": {"default": ["curl"]}, "pad": ""#.to_vec();
        too_big.resize(too_big.len() + 70_000, b' ');
        too_big.extend_from_slice(b"\"}");
        let cases: [(&str, Option<&[u8]>); 5] = [
            ("8.4.1", None),
            ("8.4.2", Some(b"{}")),
            ("8.4.3", Some(b"")),
            ("8.4.4", Some(b"{\"extensions\": {\"default\": \"curl\"}}")),
            ("8.4.5", Some(&too_big)),
        ];
        for (version, manifest) in cases {
            php_build(&paths, version, manifest, &["curl"]);
            let php = php_lines_configured(&paths, &installed("php", &[version])).unwrap();
            let ini = render_php_ini(&paths, &php[0]).unwrap();
            assert_eq!(load_lines(&ini), Vec::<&str>::new(), "{version}");
            assert!(ini.ends_with("include_path = \".\"\n"), "{version}: {ini}");
            assert_eq!(php[0].extensions.notes.len(), 1, "{version}");
        }
        assert_eq!(
            generate(&paths, &installed("php", &["8.4.1"]), &[]).unwrap(),
            ["PHP 8.4 (8.4.1): no default extension is loaded: the build has no ck-runtime.json"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_manifest_is_not_followed() {
        let (root, paths) = profile("config-ext-link");
        let real = root.path().join("elsewhere.json");
        fs::write(&real, br#"{"extensions": {"default": ["curl"]}}"#).unwrap();
        let build = php_build(&paths, "8.4.8", None, &["curl"]);
        std::os::unix::fs::symlink(&real, build.join("ck-runtime.json")).unwrap();
        let php = php_lines_configured(&paths, &installed("php", &["8.4.8"])).unwrap();
        assert_eq!(
            load_lines(&render_php_ini(&paths, &php[0]).unwrap()),
            Vec::<&str>::new()
        );
        assert_eq!(php[0].extensions.notes.len(), 1);
    }

    #[test]
    fn an_installed_php_line_without_a_fixed_port_is_refused() {
        let (_root, paths) = profile("config-no-port");
        let result = generate(&paths, &installed("php", &["8.6.1"]), &[]);
        assert!(
            matches!(result, Err(Error::Internal(ref message)) if message.contains("PHP 8.6")),
            "{result:?}"
        );
        assert!(!paths.config_dir().join("php-8.6.ini").exists());
    }

    const SETTINGS_MANIFEST: &[u8] = br#"{"extensions": {
        "builtin": ["pdo"],
        "default": ["curl", "opcache", "intl"],
        "optional": ["soap", "ftp"]
    }}"#;

    #[test]
    fn a_line_with_settings_renders_its_fields_then_directives_then_the_contract() {
        let (_root, paths) = profile("config-settings-ini");
        let build = php_build(
            &paths,
            "8.4.8",
            Some(SETTINGS_MANIFEST),
            &["curl", "opcache", "intl", "soap", "ftp"],
        );
        let settings = PhpSettings {
            ini: PhpIni {
                memory_limit_mb: Some(-1),
                upload_max_filesize_mb: Some(64),
                post_max_size_mb: Some(128),
                max_execution_time: Some(120),
                max_input_vars: Some(5_000),
                display_errors: Some(false),
                opcache_enable: Some(true),
                error_reporting: Some(ErrorReporting::NoDeprecated),
                date_timezone: Some("Asia/Yangon".to_owned()),
                ..PhpIni::default()
            },
            // CRLF, a blank line and no final newline.
            directives: "xdebug.mode = debug\r\n\r\n  extension_dir = /elsewhere".to_owned(),
            extensions: php_settings::ExtensionChoices {
                enable: ["soap".to_owned()].into(),
                disable: ["intl".to_owned()].into(),
            },
            ..PhpSettings::default()
        };
        php_settings::save(&paths, "8.4", &settings).unwrap();
        let php = php_lines_configured(&paths, &installed("php", &["8.4.8"])).unwrap();
        let ini = render_php_ini(&paths, &php[0]).unwrap();
        let path = |rest: &str| ConfigPath::new(&build.join(rest)).unwrap().php();
        assert_eq!(
            ini,
            format!(
                r#"; Generated by CK Dev for PHP 8.4 (8.4.8). Do not edit: this
; file is regenerated from the installed runtimes at every start.

; The settings chosen in CK Dev; any other keeps PHP's own value.
memory_limit = -1
upload_max_filesize = 64M
post_max_size = 128M
max_execution_time = 120
max_input_vars = 5000
display_errors = Off
opcache.enable = On
error_reporting = E_ALL & ~E_DEPRECATED
date.timezone = "Asia/Yangon"

; Additional directives, as entered in CK Dev.
xdebug.mode = debug
extension_dir = /elsewhere

; The D24 relocation contract: nothing about the install location is baked
; into the PHP build, so the app passes these paths at run time. They come
; last, so a directive above never overrides them.
extension_dir = {ext}
openssl.cafile = {cafile}
curl.cainfo = {cafile}
include_path = "."

; The build's default extensions (D9) and the ones turned on in CK Dev,
; from its ck-runtime.json.
extension=curl
zend_extension={opcache}
extension=soap
"#,
                ext = path("ext"),
                cafile = path("etc/ssl/cert.pem"),
                opcache = path("ext/opcache.so"),
            )
        );

        let mut line = php.into_iter().next().unwrap();
        line.settings.ini = PhpIni {
            memory_limit_mb: Some(256),
            short_open_tag: Some(true),
            error_reporting: Some(ErrorReporting::ErrorsOnly),
            ..PhpIni::default()
        };
        let ini = render_php_ini(&paths, &line).unwrap();
        for wanted in [
            "\nmemory_limit = 256M\n",
            "\nshort_open_tag = On\n",
            "\nerror_reporting = E_ERROR | E_PARSE | E_CORE_ERROR | E_COMPILE_ERROR | E_USER_ERROR | E_RECOVERABLE_ERROR\n",
            "\ndate.timezone = UTC\n",
        ] {
            assert!(ini.contains(wanted), "{wanted:?}: {ini}");
        }

        // A value that got past the store is refused at render time.
        line.settings.directives = "zend_extension = /tmp/evil.so".to_owned();
        let error = render_php_ini(&paths, &line).unwrap_err().to_string();
        assert!(
            error.contains(&php_settings::store_path(&paths).display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn the_fpm_pool_renders_the_users_values_over_the_defaults() {
        let paths = fixture_paths();
        let mut php = php_lines(&paths, &installed("php", &["8.5.13-ck1"])).unwrap();
        let pool = |line: &PhpLine| {
            let conf = render_php_fpm(&paths, line, None).unwrap();
            let start = conf.find("pm = ").unwrap();
            let end = conf.find("; Worker stderr").unwrap();
            conf[start..end].to_owned()
        };
        assert_eq!(
            pool(&php[0]),
            "pm = dynamic\npm.max_children = 5\npm.start_servers = 2\n\
             pm.min_spare_servers = 1\npm.max_spare_servers = 3\n"
        );
        php[0].settings.fpm = php_settings::FpmPool {
            max_children: Some(20),
            start_servers: Some(4),
            max_spare_servers: Some(8),
            request_terminate_timeout: Some(90),
            ..php_settings::FpmPool::default()
        };
        assert_eq!(
            pool(&php[0]),
            "pm = dynamic\npm.max_children = 20\npm.start_servers = 4\n\
             pm.min_spare_servers = 1\npm.max_spare_servers = 8\n\
             request_terminate_timeout = 90\n"
        );
        for (mode, word) in [(PmMode::Static, "static"), (PmMode::Ondemand, "ondemand")] {
            php[0].settings.fpm = php_settings::FpmPool {
                pm: Some(mode),
                max_children: Some(2),
                ..php_settings::FpmPool::default()
            };
            assert_eq!(pool(&php[0]), format!("pm = {word}\npm.max_children = 2\n"));
        }
        php[0].settings.fpm = php_settings::FpmPool {
            max_children: Some(2),
            ..php_settings::FpmPool::default()
        };
        assert!(render_php_fpm(&paths, &php[0], None).is_err());
    }

    #[test]
    fn the_extension_choices_are_checked_against_the_build() {
        let (root, paths) = profile("config-settings-ext");
        let build = php_build(
            &paths,
            "8.4.8",
            Some(SETTINGS_MANIFEST),
            &["curl", "opcache", "intl", "soap"],
        );
        let installed = installed("php", &["8.4.8"]);
        let store = php_settings::store_path(&paths);
        let choose = |enable: &[&str], disable: &[&str]| {
            let text = serde_json::json!({"8.4": {"extensions": {
                "enable": enable, "disable": disable,
            }}});
            fs::write(&store, text.to_string()).unwrap();
        };
        let loaded = || {
            let php = php_lines_configured(&paths, &installed).unwrap();
            let names: Vec<String> = php[0]
                .extensions
                .load
                .iter()
                .map(|load| match load {
                    php_manifest::Load::Shared(name) => name.clone(),
                    php_manifest::Load::Zend(_) => "opcache".to_owned(),
                })
                .collect();
            (names, php[0].extensions.notes.clone())
        };

        choose(&["soap"], &["curl", "opcache"]);
        assert_eq!(loaded().0, ["intl", "soap"]);

        choose(&[], &["xsl"]);
        let (names, notes) = loaded();
        assert_eq!(names, ["curl", "intl", "opcache"]);
        assert!(notes.iter().any(|note| note.contains("xsl")), "{notes:?}");
        let stale = php_settings::PhpSettings {
            extensions: php_settings::ExtensionChoices {
                disable: ["xsl".to_owned()].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(php_settings::check(&paths, "8.4", &stale).is_err());

        for (enable, disable, why) in [
            (&["xsl"][..], &[][..], "not an extension of this build"),
            (&["pdo"][..], &[][..], "built into PHP"),
            (&[][..], &["pdo"][..], "built into PHP"),
            (&["ftp"][..], &[][..], "ext/ftp.so is not installed"),
        ] {
            choose(enable, disable);
            let error = php_lines_configured(&paths, &installed)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains(why), "{enable:?} {disable:?}: {error}");
            assert!(error.contains(&store.display().to_string()), "{error}");
            assert!(generate(&paths, &installed, &[]).is_err());
            assert!(!php_ini_path(&paths, "8.4").exists());
        }
        let so = build.join("ext").join("ftp.so");
        fs::create_dir(&so).unwrap();
        let outside = root.path().join("ftp.so");
        fs::write(&outside, b"inert").unwrap();
        let refused = || {
            choose(&["ftp"], &[]);
            let error = php_lines_configured(&paths, &installed)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains("ext/ftp.so is not installed"), "{error}");
        };
        refused();
        #[cfg(unix)]
        {
            fs::remove_dir(&so).unwrap();
            std::os::unix::fs::symlink(&outside, &so).unwrap();
            refused();
        }

        choose(&["soap"], &["curl"]);
        let info = php_settings::info(&paths, "8.4").unwrap();
        let listed: Vec<(&str, php_settings::ExtensionClass, bool)> = info
            .extensions
            .iter()
            .map(|ext| (ext.name.as_str(), ext.class, ext.enabled))
            .collect();
        use php_settings::ExtensionClass as Class;
        assert_eq!(
            listed,
            [
                ("curl", Class::Default, false),
                ("ftp", Class::Optional, false),
                ("intl", Class::Default, true),
                ("opcache", Class::Default, true),
                ("pdo", Class::Builtin, true),
                ("soap", Class::Optional, true),
            ]
        );
    }

    #[test]
    fn a_corrupt_settings_store_refuses_the_render_and_names_the_file() {
        let (_root, paths) = profile("config-settings-corrupt");
        php_build(&paths, "8.5.13-ck1", Some(SETTINGS_MANIFEST), &["curl"]);
        let installed = installed("php", &["8.5.13-ck1"]);
        let store = php_settings::store_path(&paths);
        for text in [
            "{not json",
            r#"{"8.5":{"ini":{"memory_limit_mb":1}}}"#,
            r#"{"8.5":{"directives":"[PHP]"}}"#,
        ] {
            fs::write(&store, text).unwrap();
            let error = generate(&paths, &installed, &[]).unwrap_err().to_string();
            assert!(
                error.contains(&store.display().to_string()),
                "{text}: {error}"
            );
            assert!(!php_ini_path(&paths, "8.5").exists());
        }
    }

    #[test]
    fn a_site_follows_its_lines_upload_and_time_limits() {
        let paths = fixture_paths();
        let mut php = php_lines(&paths, &installed("php", &["8.5.13-ck1", "8.4.8"])).unwrap();
        let sites = vec![
            site("alpha", "/ck-fixture/projects/alpha", "8.4", false),
            site("zulu", "/ck-fixture/projects/zulu", "8.5", false),
        ];
        let block = |php: &[PhpLine], slug: &str| {
            let nginx = render_nginx(
                &paths,
                php,
                &NginxSettings::default(),
                &WebTools::default(),
                &sites,
                &[],
            )
            .unwrap();
            let start = nginx.find(&format!("server_name {slug}.test;")).unwrap();
            let end = start + nginx[start..].find("location ~ /\\.").unwrap();
            nginx[start..end].to_owned()
        };
        let limits = |block: &str| {
            block
                .lines()
                .map(str::trim)
                .filter(|line| {
                    line.starts_with("client_max_body_size")
                        || line.starts_with("fastcgi_read_timeout")
                })
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(limits(&block(&php, "alpha")), Vec::<String>::new());

        let cases = [
            (
                (Some(64), Some(128), None),
                vec!["client_max_body_size 128m;"],
            ),
            // Only upload set: PHP's own post_max_size is 8M.
            ((Some(4), None, None), vec!["client_max_body_size 8m;"]),
            ((None, None, Some(600)), vec!["fastcgi_read_timeout 660s;"]),
            // Never below the http block's 300 s.
            ((None, None, Some(10)), vec!["fastcgi_read_timeout 300s;"]),
            // 0 is no limit in PHP: a day, plus the margin.
            ((None, None, Some(0)), vec!["fastcgi_read_timeout 86460s;"]),
        ];
        for ((upload, post, time), wanted) in cases {
            php[0].settings.ini = PhpIni {
                upload_max_filesize_mb: upload,
                post_max_size_mb: post,
                max_execution_time: time,
                ..PhpIni::default()
            };
            assert_eq!(
                limits(&block(&php, "alpha")),
                wanted,
                "{upload:?} {post:?} {time:?}"
            );
            assert_eq!(limits(&block(&php, "zulu")), Vec::<String>::new());
        }
    }

    #[test]
    fn the_nginx_settings_render_into_the_http_block_only() {
        let paths = fixture_paths();
        let mut php = php_lines(&paths, &installed("php", &["8.5.13-ck1", "8.4.8"])).unwrap();
        php[0].settings.ini.post_max_size_mb = Some(32);
        let sites = vec![
            site("alpha", "/ck-fixture/projects/alpha", "8.4", false),
            site("zulu", "/ck-fixture/projects/zulu", "8.5", false),
        ];
        let settings = NginxSettings {
            client_max_body_size_mb: Some(512),
            keepalive_timeout: Some(15),
        };
        let nginx =
            render_nginx(&paths, &php, &settings, &WebTools::default(), &sites, &[]).unwrap();
        let unset = render_nginx(
            &paths,
            &php,
            &NginxSettings::default(),
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap();

        let http = "    access_log off;\n    client_max_body_size 512m;\n    keepalive_timeout 15s;\n    # phpMyAdmin's imports run long.\n";
        assert!(nginx.contains(http), "{nginx}");
        let http_unset = "    access_log off;\n    client_max_body_size 64m;\n    # phpMyAdmin's imports run long.\n";
        assert!(unset.contains(http_unset), "{unset}");
        assert_eq!(nginx.replacen(http, http_unset, 1), unset);
        for line in nginx
            .lines()
            .filter(|line| line.trim_start().starts_with("listen"))
        {
            assert!(line.trim_start().starts_with("listen 127.0.0.1:"), "{line}");
        }
        let block = |name: &str| {
            let start = nginx.find(&format!("server_name {name};")).unwrap();
            let end = start + nginx[start..].find("\n    }\n").unwrap();
            nginx[start..end].to_owned()
        };
        assert!(block("alpha.test").contains("client_max_body_size 32m;"));
        assert!(!block("zulu.test").contains("client_max_body_size"));
        assert!(!block("localhost 127.0.0.1").contains("client_max_body_size"));

        let error = render_nginx(
            &paths,
            &php,
            &NginxSettings {
                keepalive_timeout: Some(99_999),
                ..NginxSettings::default()
            },
            &WebTools::default(),
            &sites,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(&Service::Nginx.store_path(&paths).display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn the_mysql_settings_render_before_the_fixed_lines() {
        let paths = fixture_paths();
        let settings = MysqlSettings {
            max_connections: Some(300),
            innodb_buffer_pool_size_mb: Some(512),
            max_allowed_packet_mb: Some(256),
        };
        let cnf = render_mysql(&paths, &settings).unwrap();
        let unset = render_mysql(&paths, &MysqlSettings::default()).unwrap();
        let user = "# Set in CK Dev. They come first, so the fixed lines below win.\nmax_connections = 300\ninnodb_buffer_pool_size = 512M\nmax_allowed_packet = 256M\n";
        assert!(
            cnf.contains(&format!("[mysqld]\n{user}bind-address = 127.0.0.1\n")),
            "{cnf}"
        );
        assert_eq!(cnf.replacen(user, "", 1), unset);
        assert!(unset.contains("[mysqld]\nbind-address = 127.0.0.1\n"));
        assert_eq!(cnf.matches("bind-address").count(), 1);
        assert_eq!(cnf.matches("\nmysqlx = OFF\n").count(), 1);
        assert!(!cnf.contains("mysqlx_"), "{cnf}");

        let one = render_mysql(
            &paths,
            &MysqlSettings {
                max_allowed_packet_mb: Some(16),
                ..MysqlSettings::default()
            },
        )
        .unwrap();
        assert!(one.contains("win.\nmax_allowed_packet = 16M\nbind-address"));
        assert!(!one.contains("max_connections") && !one.contains("innodb_buffer_pool_size"));

        let error = render_mysql(
            &paths,
            &MysqlSettings {
                innodb_buffer_pool_size_mb: Some(1),
                ..MysqlSettings::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(&Service::Mysql.store_path(&paths).display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn a_corrupt_service_settings_store_refuses_the_render() {
        for (service, text) in [
            (Service::Nginx, r#"{"listen":"0.0.0.0:80"}"#),
            (Service::Nginx, r#"{"client_max_body_size_mb":0}"#),
            (Service::Mysql, r#"{"port":3306}"#),
            (Service::Mysql, r#"{"max_allowed_packet_mb":4096}"#),
            (Service::Mysql, "{not json"),
        ] {
            let (_root, paths) = profile("config-service-corrupt");
            let store = service.store_path(&paths);
            fs::write(&store, text).unwrap();
            let error = generate(&paths, &installed("php", &["8.5.13-ck1"]), &[])
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&store.display().to_string()),
                "{text}: {error}"
            );
            assert_eq!(tree(&paths.config_dir()), Vec::new(), "{text}");
        }
    }

    #[test]
    fn the_viewer_ids_name_the_generated_paths() {
        use crate::config_view::ConfigId;

        let paths = fixture_paths();
        let php = php_lines(&paths, &installed("php", &["8.5.13-ck1", "8.4.8"])).unwrap();
        let rendered = render(
            &paths,
            &php,
            &ServiceStores::default(),
            &test_secret(),
            &WebTools::default(),
            &[],
            &[],
        )
        .unwrap();
        let mut ids = vec![ConfigId::Nginx, ConfigId::Mysql];
        for line in ["8.4", "8.5"] {
            ids.push(format!("php-ini:{line}").parse().unwrap());
            ids.push(format!("php-fpm:{line}").parse().unwrap());
        }
        let viewed: Vec<PathBuf> = ids.iter().map(|id| id.path(&paths)).collect();
        let phpmyadmin = paths.config_dir().join("phpmyadmin").join("config.inc.php");
        for (path, _) in &rendered {
            if *path == phpmyadmin {
                assert!(!viewed.contains(path));
            } else {
                assert!(viewed.contains(path), "{} has no id", path.display());
            }
        }
        assert_eq!(viewed.len(), rendered.len() - 1);
        // `valkey.conf` is added by `generate`, outside `render`.
        assert_eq!(ConfigId::Valkey.path(&paths), valkey_conf_path(&paths));
    }

    #[test]
    fn valkey_conf_binds_loopback_and_quotes_a_data_path_with_a_space() {
        let paths = fixture_paths();
        assert_eq!(
            render_valkey(&paths, 16_379).unwrap(),
            r#"# Generated by CK Dev. Do not edit: this file is regenerated from the
# installed runtimes at every start. The adapter starts valkey-server with
# this file.

# Loopback only (D20). There is no password, so protected mode stays on.
bind 127.0.0.1
protected-mode yes
port 16379
daemonize no
# The data lives outside runtimes/, so upgrades and uninstalls never touch it.
dir "/ck-fixture/Application Support/db/valkey"
logfile ""
save 3600 1 300 100 60 10000
appendonly no
enable-protected-configs no
enable-debug-command no
enable-module-command no
"#
        );
        assert!(
            render_valkey(&paths, 40_001)
                .unwrap()
                .contains("\nport 40001\n")
        );
    }

    #[test]
    fn valkey_conf_is_generated_only_while_valkey_is_installed() {
        let (_root, paths) = profile("config-valkey");
        generate(&paths, &[], &[]).unwrap();
        assert!(!valkey_conf_path(&paths).exists());
        generate(&paths, &installed("valkey", &["9.2.2-ck1"]), &[]).unwrap();
        assert_eq!(
            fs::read_to_string(valkey_conf_path(&paths)).unwrap(),
            render_valkey(&paths, ports::VALKEY).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn sendmail_path_names_mailpit_only_while_it_is_installed() {
        let (_root, paths) = profile("config-sendmail");
        let settings = PhpSettings {
            directives: "sendmail_path = /usr/sbin/sendmail -t -i".to_owned(),
            ..PhpSettings::default()
        };
        php_settings::save(&paths, "8.4", &settings).unwrap();
        let php = installed("php", &["8.4.8", "8.5.13-ck1"]);
        let ini = |line: &str| fs::read_to_string(php_ini_path(&paths, line)).unwrap();

        generate(&paths, &php, &[]).unwrap();
        assert!(!ini("8.5").contains("sendmail_path"), "{}", ini("8.5"));

        let with_mailpit = [php.clone(), installed("mailpit", &["1.35.1-ck1"])].concat();
        let notes = generate(&paths, &with_mailpit, &[]).unwrap();
        assert!(
            !notes.iter().any(|note| note.contains("sendmail_path")),
            "{notes:?}"
        );
        let program = paths.data.join("runtimes/mailpit/1.35.1-ck1/bin/mailpit");
        let line = format!(
            "\nsendmail_path = \"'{}' sendmail -S 127.0.0.1:{}\"\n",
            program.display(),
            ports::MAIL_SMTP
        );
        for php_line in ["8.4", "8.5"] {
            assert!(ini(php_line).contains(&line), "{}", ini(php_line));
        }
        let ours = ini("8.4").find(&line).unwrap();
        let theirs = ini("8.4")
            .find("\nsendmail_path = /usr/sbin/sendmail -t -i\n")
            .unwrap();
        assert!(ours < theirs, "the user's directive must come last");
    }

    #[test]
    fn sendmail_command_quotes_a_space_and_skips_what_it_cannot_quote() {
        assert_eq!(
            sendmail_command(Path::new("/Users/a b/ck-dev/bin/mailpit"), 11_025).unwrap(),
            "'/Users/a b/ck-dev/bin/mailpit' sendmail -S 127.0.0.1:11025"
        );
        for path in [
            "/it's/mailpit",
            "/a\"b/mailpit",
            "/a\\b/mailpit",
            "/a$b/mailpit",
            "/a\nb",
        ] {
            let note = sendmail_command(Path::new(path), 11_025).unwrap_err();
            assert!(
                note.contains("sendmail_path is left unset"),
                "{path:?}: {note}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_mailpit_path_with_a_quote_is_skipped_with_a_note() {
        let root = TempDir::new("config-sendmail-quote");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("it's data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let runtimes = [
            installed("php", &["8.5.13-ck1"]),
            installed("mailpit", &["1.35.1-ck1"]),
        ]
        .concat();
        let notes = generate(&paths, &runtimes, &[]).unwrap();
        let skipped: Vec<_> = notes
            .iter()
            .filter(|note| note.contains("sendmail_path"))
            .collect();
        assert_eq!(skipped.len(), 1, "{notes:?}");
        assert!(skipped[0].contains("cannot be quoted safely"), "{notes:?}");
        let ini = fs::read_to_string(php_ini_path(&paths, "8.5")).unwrap();
        assert!(!ini.contains("sendmail_path"), "{ini}");
    }
}
