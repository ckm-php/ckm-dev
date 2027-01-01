//! MySQL's optional password for `root` on 127.0.0.1 only (Unix); the socket never asks. The
//! password is never stored, just a flag tied to the datadir's `server-uuid`; changes are checked
//! and rolled back ([`apply`]).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config;
use crate::error::{Error, Result, escape_untrusted};
use crate::install;
use crate::ipc::protocol::ServiceStatus;
use crate::layout;
use crate::password::{Change, Login, Password, PasswordStatus};
use crate::paths::Paths;
use crate::ports;
use crate::service::restart::{self, Session};
use crate::service::{ServiceId, ServiceState};
use crate::service_settings;
use crate::supervisor::registry;

const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
/// A check file older than this outlived its run.
const LEFT_BEHIND_AFTER: Duration = Duration::from_secs(60);
/// The only plugin whose previous password is restored.
const PLUGIN: &str = "caching_sha2_password";

/// `{}` or no file is no password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MysqlAuth {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    password: bool,
    /// The `server-uuid` the password was set on.
    #[serde(skip_serializing_if = "Option::is_none")]
    datadir: Option<String>,
}

pub(crate) fn store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("mysql-auth.json")
}

fn load(paths: &Paths) -> Result<MysqlAuth> {
    service_settings::read_store(&store_path(paths))
}

/// A new datadir has no password.
pub(crate) fn forget(paths: &Paths) -> Result<()> {
    service_settings::restore_store(&store_path(paths), None)
}

/// A new datadir gets a new `server-uuid`; `None` before first run.
fn datadir_id(paths: &Paths) -> Result<Option<String>> {
    let path = paths.mysql_data_dir().join("auto.cnf");
    let Some((file, _)) = layout::open_regular_no_follow(&path)? else {
        return Ok(None);
    };
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(file, 4096), &mut text)
        .map_err(|e| Error::io("read", &path, e))?;
    Ok(text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("server-uuid="))
        .map(str::trim)
        .find(|uuid| is_uuid(uuid))
        .map(str::to_owned))
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn password_set(paths: &Paths) -> Result<bool> {
    let stored = load(paths)?;
    Ok(stored.password && stored.datadir.is_some() && stored.datadir == datadir_id(paths)?)
}

/// The stored choice for the datadir on disk, and whether it can be changed here.
pub fn status(paths: &Paths) -> Result<PasswordStatus> {
    Ok(PasswordStatus {
        password: password_set(paths)?,
        unavailable: (!cfg!(unix)).then(not_supported),
    })
}

fn not_supported() -> String {
    "A MySQL password needs MySQL's private socket, which CK Dev has on Linux and macOS only"
        .to_owned()
}

/// The session's `sql_mode` is empty, so `\` escapes too.
fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

fn option_value(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Auth {
    hex: String,
}

/// Server operations, faked in tests.
pub(crate) trait Server {
    /// Refused unless it can be put back.
    fn auth(&self) -> Result<Auth>;
    fn restore(&self, auth: &Auth) -> Result<()>;
    fn set_password(&self, password: Option<&Password>) -> Result<()>;
    fn tcp_login(&self, password: Option<&Password>) -> Result<Login>;
    fn x_protocol_active(&self) -> Result<bool>;
}

/// Runs the runtime's `mysql` with a cleared environment.
pub(crate) struct Client {
    program: PathBuf,
    /// Its `[client]` names the socket.
    defaults: PathBuf,
    port: u16,
    /// `HOME` too, so no `~/.mylogin.cnf` is read.
    run: PathBuf,
}

impl Client {
    pub(crate) fn for_profile(paths: &Paths) -> Result<Self> {
        if !cfg!(unix) {
            return Err(Error::Internal(not_supported()));
        }
        let installed = install::installed(paths)?;
        let Some(mysql) = registry::selected(paths, &installed, "mysql")? else {
            return Err(Error::Internal("MySQL is not installed".to_owned()));
        };
        Ok(Self::on(
            paths,
            &paths.runtime_dir(&mysql.name, &mysql.version),
            ports::MYSQL,
        ))
    }

    pub(crate) fn on(paths: &Paths, root: &Path, port: u16) -> Self {
        Self {
            program: root.join("bin").join("mysql"),
            defaults: config::mysql_cnf_path(paths),
            port,
            run: paths.run_dir(),
        }
    }

    /// `--defaults-file` must be the first argument.
    fn command(&self, defaults: &Path) -> Command {
        let mut option = std::ffi::OsString::from("--defaults-file=");
        option.push(defaults);
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("HOME", &self.run)
            .env("MYSQL_HISTFILE", "/dev/null")
            .arg(option)
            .args(["--batch", "--skip-column-names"])
            .stdin(Stdio::null());
        command
    }

    /// Runs `sql` over the socket, kept out of the binary log; errors show only the code, since the
    /// message may quote the statement.
    fn write(&self, sql: &str, what: &str) -> Result<()> {
        let mut command = self.command(&self.defaults);
        command.args(["-u", "root"]);
        let input = format!("SET SESSION sql_mode = '';\nSET SESSION sql_log_bin = 0;\n{sql}\n");
        let output = config::run_bounded_with_input(
            command,
            input.into_bytes(),
            "run",
            &self.program,
            CLIENT_TIMEOUT,
        )?;
        if output.status.success() {
            return Ok(());
        }
        Err(Error::Internal(format!(
            "MySQL did not {what}: {}",
            error_code(&output.stderr)
        )))
    }

    /// A new private option file, removed when the guard drops.
    fn check_file(&self, password: Option<&Password>) -> Result<CheckFile> {
        let mut id = [0_u8; 8];
        getrandom::fill(&mut id)
            .map_err(|e| Error::Internal(format!("no OS randomness for a file name: {e}")))?;
        let name: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = self.run.join(format!("mysql-check-{name}.cnf"));
        let mut text = format!(
            "[client]\nhost = 127.0.0.1\nport = {}\nprotocol = TCP\nuser = root\n\
             get-server-public-key\n",
            self.port
        );
        if let Some(password) = password {
            text.push_str(&format!("password = {}\n", option_value(password.as_str())));
        }
        let mut file = layout::private_file_options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| Error::io("create", &path, e))?;
        let guard = CheckFile(path);
        file.write_all(text.as_bytes())
            .map_err(|e| Error::io("write", &guard.0, e))?;
        Ok(guard)
    }
}

struct CheckFile(PathBuf);

/// Removes old check files, which may hold a password; young ones may be in use. Best effort.
pub(crate) fn sweep_check_files(paths: &Paths) {
    let Ok(entries) = fs::read_dir(paths.run_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("mysql-check-")
            && name.ends_with(".cnf")
            && entry.metadata().is_ok_and(|meta| {
                meta.is_file()
                    && meta
                        .modified()
                        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFT_BEHIND_AFTER))
            })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

impl Drop for CheckFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Client {
    fn read(&self, sql: &str) -> Result<String> {
        let mut command = self.command(&self.defaults);
        command.args(["-u", "root", "-e"]).arg(sql);
        let output = config::run_bounded_within(command, "run", &self.program, CLIENT_TIMEOUT)?;
        if !output.status.success() {
            return Err(Error::Internal(format!(
                "MySQL did not answer on its private socket: {}",
                escape_untrusted(last_line(&output.stderr).trim())
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Server for Client {
    fn auth(&self) -> Result<Auth> {
        parse_auth(&self.read(
            "SELECT plugin, HEX(authentication_string) FROM mysql.user \
             WHERE user = 'root' AND host = '127.0.0.1'",
        )?)
    }

    fn x_protocol_active(&self) -> Result<bool> {
        let count = self.read(
            "SELECT COUNT(*) FROM information_schema.plugins \
             WHERE plugin_name = 'mysqlx' AND plugin_status = 'ACTIVE'",
        )?;
        match count.trim() {
            "0" => Ok(false),
            "1" => Ok(true),
            other => Err(Error::Internal(format!(
                "MySQL gave an unexpected answer about its X protocol: {}",
                escape_untrusted(other)
            ))),
        }
    }

    fn restore(&self, auth: &Auth) -> Result<()> {
        let hash = if auth.hex.is_empty() {
            "''".to_owned()
        } else {
            format!("0x{}", auth.hex)
        };
        self.write(
            &format!("ALTER USER 'root'@'127.0.0.1' IDENTIFIED WITH {PLUGIN} AS {hash};"),
            "take the previous password back",
        )
    }

    fn set_password(&self, password: Option<&Password>) -> Result<()> {
        let value = sql_string(password.map(Password::as_str).unwrap_or_default());
        self.write(
            &format!("ALTER USER 'root'@'127.0.0.1' IDENTIFIED BY {value};"),
            "take the password",
        )
    }

    fn tcp_login(&self, password: Option<&Password>) -> Result<Login> {
        let file = self.check_file(password)?;
        let mut command = self.command(&file.0);
        command.args(["-e", "SELECT CURRENT_USER()"]);
        let output = config::run_bounded_within(command, "run", &self.program, CLIENT_TIMEOUT)?;
        drop(file);
        let stdout = String::from_utf8_lossy(&output.stdout);
        if output.status.success() && stdout.trim() == "root@127.0.0.1" {
            return Ok(Login::Accepted);
        }
        if String::from_utf8_lossy(&output.stderr).contains("ERROR 1045 ") {
            return Ok(Login::Refused);
        }
        let line = last_line(&output.stderr);
        let shown = match password {
            Some(password) if line.contains(password.as_str()) => {
                "(the message names the password, so it is not shown)".to_owned()
            }
            _ => escape_untrusted(line.trim()),
        };
        Err(Error::Internal(format!(
            "a login on 127.0.0.1:{} failed: {shown}",
            self.port
        )))
    }
}

fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("(no output)")
        .to_owned()
}

/// The error code only.
fn error_code(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.split_whitespace()
        .skip_while(|word| *word != "ERROR")
        .nth(1)
        .filter(|code| code.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or_else(
            || "it gave no error code".to_owned(),
            |code| format!("error {code}"),
        )
}

/// Anything but our plugin with hex data is refused, as it could not be restored.
fn parse_auth(output: &str) -> Result<Auth> {
    let mut rows = output.lines().filter(|line| !line.is_empty());
    let (Some(row), None) = (rows.next(), rows.next()) else {
        return Err(Error::Internal(
            "MySQL has no single root@127.0.0.1 account, so no password can be set; \
             it is created when CK Dev builds the datadir"
                .to_owned(),
        ));
    };
    let (plugin, hex) = row.split_once('\t').unwrap_or((row, ""));
    if plugin != PLUGIN {
        return Err(Error::Internal(format!(
            "root@127.0.0.1 logs in with {}, not {PLUGIN}, so CK Dev leaves its password alone",
            escape_untrusted(plugin)
        )));
    }
    if hex.len() % 2 != 0 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Internal(
            "root@127.0.0.1's current password is stored in a form CK Dev cannot put back, \
             so nothing was changed"
                .to_owned(),
        ));
    }
    Ok(Auth {
        hex: hex.to_owned(),
    })
}

/// [`apply`] on the running MySQL. The CLI has no cross-process gate, like `ck apply`.
pub async fn apply_running<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
    change: &Change,
) -> Result<()> {
    let server = Client::for_profile(paths)?;
    let running =
        session
            .status()
            .await?
            .unwrap_or_default()
            .iter()
            .any(|status: &ServiceStatus| {
                status.id.as_str() == "mysql" && status.state == ServiceState::Running
            });
    if !running {
        return Err(Error::Internal(
            "MySQL is not running: start it, then change the password again".to_owned(),
        ));
    }
    apply(paths, &server, change)
}

/// Changes the password, keeping it only if the login check passes; otherwise the store and
/// previous hash come back. A clear writes the store first, a set the account first, so the store
/// never claims a password the account lacks. A set is refused while the X plugin is active.
pub(crate) fn apply(paths: &Paths, server: &impl Server, change: &Change) -> Result<()> {
    sweep_check_files(paths);
    let Some(datadir) = datadir_id(paths)? else {
        return Err(Error::Internal(
            "MySQL's datadir has no server id yet: start MySQL once, then set the password"
                .to_owned(),
        ));
    };
    // The X protocol socket lets anyone in as `root@localhost`, so a TCP password would protect
    // nothing.
    if matches!(change, Change::Set(_)) && server.x_protocol_active()? {
        return Err(Error::Internal(
            "MySQL is still running with its X protocol on. Restart MySQL \
             (Apply changes & restart), then set the password."
                .to_owned(),
        ));
    }
    let store = store_path(paths);
    let before = service_settings::snapshot_store(&store)?;
    let old = server.auth()?;
    let mut written = None;
    let Err(reason) = change_and_check(paths, server, change, datadir, &mut written) else {
        return Ok(());
    };
    let mut problems = Vec::new();
    match change {
        // Account first, so the store claims the password only once restored.
        Change::Clear => match server.restore(&old) {
            Ok(()) => problems.extend(service_settings::restore_own_store(&store, before, written)),
            Err(error) => problems.push(format!(
                "the previous password could not be put back, so no password is recorded: \
                 {error}"
            )),
        },
        Change::Set(_) => {
            problems.extend(service_settings::restore_own_store(&store, before, written));
            if let Err(error) = server.restore(&old) {
                problems.push(format!(
                    "the previous password could not be put back: {error}"
                ));
            }
        }
    }
    let mut message = if problems.is_empty() {
        format!("The MySQL password was not changed, so the previous login is back: {reason}")
    } else {
        format!(
            "The MySQL password was not changed ({reason}), and the previous login could not \
             all be put back: {}",
            problems.join("; ")
        )
    };
    if let Some(log) = restart::log_tail(paths, &ServiceId::new("mysql")?) {
        message.push('\n');
        message.push_str(&log);
    }
    Err(Error::Internal(message))
}

/// `written` gets the store's bytes once written.
fn change_and_check(
    paths: &Paths,
    server: &impl Server,
    change: &Change,
    datadir: String,
    written: &mut Option<Option<Vec<u8>>>,
) -> Result<()> {
    let password = match change {
        Change::Set(password) => Some(password),
        Change::Clear => None,
    };
    if password.is_some() {
        server.set_password(password)?;
    }
    let store = store_path(paths);
    // Recorded first, so a half write is still undone.
    *written = Some(None);
    let auth = MysqlAuth {
        password: password.is_some(),
        datadir: password.is_some().then_some(datadir),
    };
    service_settings::write_store(paths, &store, &auth)?;
    *written = Some(service_settings::snapshot_store(&store)?);
    if password.is_none() {
        server.set_password(None)?;
    }
    match password {
        Some(password) => {
            if server.tcp_login(Some(password))? != Login::Accepted {
                return Err(Error::Internal(
                    "127.0.0.1 refused the new password".to_owned(),
                ));
            }
            if server.tcp_login(None)? != Login::Refused {
                return Err(Error::Internal(
                    "127.0.0.1 still logs in without a password".to_owned(),
                ));
            }
        }
        None => {
            if server.tcp_login(None)? != Login::Accepted {
                return Err(Error::Internal(
                    "127.0.0.1 still asks for a password".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    const UUID: &str = "1b5e0c1a-0f00-11f0-8a3b-0242ac120002";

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

    fn write_uuid(paths: &Paths, uuid: &str) {
        fs::create_dir_all(paths.mysql_data_dir()).unwrap();
        fs::write(
            paths.mysql_data_dir().join("auto.cnf"),
            format!("[auto]\nserver-uuid={uuid}\n"),
        )
        .unwrap();
    }

    #[test]
    fn the_store_counts_only_for_its_own_datadir_and_refuses_unknown_fields() {
        let (_root, paths) = profile("mysql-auth-store");
        let path = store_path(&paths);
        assert!(!status(&paths).unwrap().password);

        write_uuid(&paths, UUID);
        let set = MysqlAuth {
            password: true,
            datadir: Some(UUID.to_owned()),
        };
        service_settings::write_store(&paths, &path, &set).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{{\"password\":true,\"datadir\":\"{UUID}\"}}\n")
        );
        assert!(status(&paths).unwrap().password);

        // A rebuilt datadir has a new id, so the flag no longer counts.
        write_uuid(&paths, "2c6f1d2b-1f11-11f0-9b4c-0242ac120003");
        assert!(!status(&paths).unwrap().password);
        fs::remove_file(paths.mysql_data_dir().join("auto.cnf")).unwrap();
        assert!(!status(&paths).unwrap().password);
        write_uuid(&paths, UUID);
        fs::write(&path, "{\"password\":true}\n").unwrap();
        assert!(!status(&paths).unwrap().password);
        forget(&paths).unwrap();
        assert!(!path.exists());

        for text in [
            r#"{"password":true,"secret":"pencil"}"#,
            r#"{"password":"pencil"}"#,
        ] {
            fs::write(&path, text).unwrap();
            let error = status(&paths).unwrap_err();
            assert!(
                error.to_string().contains(&path.display().to_string()),
                "{text}: {error}"
            );
        }
    }

    #[test]
    fn quotes_and_backslashes_are_escaped_for_sql_and_option_files() {
        assert_eq!(sql_string(r#"a'b\c"d"#), r#"'a''b\\c"d'"#);
        assert_eq!(sql_string(""), "''");
        assert_eq!(option_value(r#"a'b\c"d#;"#), r#""a'b\\c\"d#;""#);
        assert_eq!(
            error_code(b"ERROR 1064 (42000) at line 3: near 'pw'"),
            "error 1064"
        );
        assert_eq!(error_code(b"something else"), "it gave no error code");
        assert_eq!(
            parse_auth("caching_sha2_password\t24410A\n").unwrap(),
            Auth {
                hex: "24410A".to_owned()
            }
        );
        assert_eq!(
            parse_auth("caching_sha2_password\t\n").unwrap(),
            Auth { hex: String::new() }
        );
        for refused in [
            "",
            "mysql_native_password\tABCD\n",
            "caching_sha2_password\tABC\n",
            "caching_sha2_password\t0x'; DROP\n",
            "caching_sha2_password\tAB\ncaching_sha2_password\tCD\n",
        ] {
            assert!(parse_auth(refused).is_err(), "{refused:?}");
        }
    }

    struct Fake {
        hex: RefCell<String>,
        broken_check: bool,
        store: PathBuf,
        seen: RefCell<Vec<String>>,
        restored: RefCell<Vec<String>>,
        broken_restore: Cell<bool>,
        x_active: Cell<bool>,
    }

    impl Fake {
        fn new(paths: &Paths, hex: &str, broken_check: bool) -> Self {
            Self {
                hex: RefCell::new(hex.to_owned()),
                broken_check,
                store: store_path(paths),
                seen: RefCell::new(Vec::new()),
                restored: RefCell::new(Vec::new()),
                broken_restore: Cell::new(false),
                x_active: Cell::new(false),
            }
        }
    }

    impl Server for Fake {
        fn auth(&self) -> Result<Auth> {
            Ok(Auth {
                hex: self.hex.borrow().clone(),
            })
        }
        fn restore(&self, auth: &Auth) -> Result<()> {
            self.restored
                .borrow_mut()
                .push(fs::read_to_string(&self.store).unwrap_or_default());
            if self.broken_restore.get() {
                return Err(Error::Internal("restore failed".to_owned()));
            }
            *self.hex.borrow_mut() = auth.hex.clone();
            Ok(())
        }
        fn set_password(&self, password: Option<&Password>) -> Result<()> {
            self.seen
                .borrow_mut()
                .push(fs::read_to_string(&self.store).unwrap_or_default());
            *self.hex.borrow_mut() = password.map_or_else(String::new, |_| "AB".repeat(35));
            Ok(())
        }
        fn tcp_login(&self, password: Option<&Password>) -> Result<Login> {
            let asks = !self.hex.borrow().is_empty();
            Ok(match password {
                _ if self.broken_check => Login::Refused,
                None if asks => Login::Refused,
                _ => Login::Accepted,
            })
        }
        fn x_protocol_active(&self) -> Result<bool> {
            Ok(self.x_active.get())
        }
    }

    #[test]
    fn a_failed_check_puts_back_the_exact_bytes_and_the_old_hash() {
        let (_root, paths) = profile("mysql-auth-rollback");
        write_uuid(&paths, UUID);
        let store = store_path(&paths);
        let set = || Change::Set(Password::new("pencil-pencil".to_owned()).unwrap());
        let before = b"{ \"password\" : false }\n";
        fs::write(&store, before).unwrap();
        // A killed check's file is swept; links and others are not.
        let run = paths.run_dir();
        layout::ensure_private_dir(&run).unwrap();
        let stale = run.join("mysql-check-0123456789abcdef.cnf");
        fs::write(&stale, "password = \"left\"\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - LEFT_BEHIND_AFTER * 2)
            .unwrap();
        let running = run.join("mysql-check-fedcba9876543210.cnf");
        fs::write(&running, "password = \"in use\"\n").unwrap();
        let target = paths.home.join("target.cnf");
        fs::write(&target, "mine\n").unwrap();
        #[cfg(unix)]
        let link = run.join("mysql-check-link.cnf");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let other = run.join("mysql.pid");
        fs::write(&other, "1\n").unwrap();
        let fake = Fake::new(&paths, "2441", true);
        let error = apply(&paths, &fake, &set()).unwrap_err().to_string();
        assert!(error.contains("the previous login is back"), "{error}");
        assert!(!error.contains("pencil-pencil"), "{error}");
        assert_eq!(fs::read(&store).unwrap(), before);
        assert_eq!(*fake.hex.borrow(), "2441");
        assert!(!stale.exists());
        assert!(running.is_file(), "another process's check keeps its file");
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine\n");
        assert!(other.is_file());

        let fake = Fake::new(&paths, "", false);
        apply(&paths, &fake, &set()).unwrap();
        assert!(status(&paths).unwrap().password);
        // The store never claims a password the account lacks.
        let claimed = fs::read_to_string(&store).unwrap();
        apply(&paths, &fake, &Change::Clear).unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap(), "{}\n");
        assert!(fake.hex.borrow().is_empty());
        assert_eq!(
            *fake.seen.borrow(),
            [
                String::from_utf8(before.to_vec()).unwrap(),
                "{}\n".to_owned()
            ]
        );
        assert_ne!(claimed, "{}\n");

        // A failed clear restores the hash before the store claims it.
        apply(&paths, &fake, &set()).unwrap();
        let claimed = fs::read(&store).unwrap();
        let hash = fake.hex.borrow().clone();
        let broken = Fake::new(&paths, &hash, true);
        let error = apply(&paths, &broken, &Change::Clear)
            .unwrap_err()
            .to_string();
        assert!(error.contains("the previous login is back"), "{error}");
        assert_eq!(*broken.restored.borrow(), ["{}\n"]);
        assert_eq!(fs::read(&store).unwrap(), claimed);
        assert_eq!(*broken.hex.borrow(), hash);
        broken.broken_restore.set(true);
        let error = apply(&paths, &broken, &Change::Clear)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no password is recorded"), "{error}");
        assert_eq!(fs::read_to_string(&store).unwrap(), "{}\n");
        assert!(!status(&paths).unwrap().password);
    }

    #[test]
    fn a_set_is_refused_while_the_x_protocol_is_on() {
        let (_root, paths) = profile("mysql-auth-xplugin");
        write_uuid(&paths, UUID);
        let store = store_path(&paths);
        let fake = Fake::new(&paths, "", false);
        fake.x_active.set(true);
        let set = Change::Set(Password::new("pencil-pencil".to_owned()).unwrap());
        let error = apply(&paths, &fake, &set).unwrap_err().to_string();
        assert_eq!(
            error,
            "MySQL is still running with its X protocol on. Restart MySQL \
             (Apply changes & restart), then set the password."
        );
        assert!(!store.exists());
        assert!(fake.seen.borrow().is_empty(), "no ALTER was run");
        assert!(fake.hex.borrow().is_empty());
        apply(&paths, &fake, &Change::Clear).unwrap();
    }
}
