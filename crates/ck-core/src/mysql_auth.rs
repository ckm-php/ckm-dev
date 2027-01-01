//! MySQL's optional password for `root` on 127.0.0.1 (Unix; the window's
//! MySQL settings and `ck mysql password`).
//!
//! - **Only TCP asks for it.** With `skip-name-resolve`, `root@127.0.0.1`
//!   (what apps reach on the port) and `root@localhost` (the private
//!   socket) are separate accounts. Only the first gets the password, so
//!   the stop helper, the terminal commands and phpMyAdmin, which all use
//!   the socket, need none.
//! - **The password is never stored.** `state/mysql-auth.json` holds only
//!   the flag and the datadir's `server-uuid`, so a rebuilt datadir does
//!   not inherit it. It is sent as SQL on stdin to the runtime's own
//!   `mysql` over the socket, with a cleared environment and a time bound,
//!   and the session writes no binary log. MySQL keeps only its hash. The
//!   login check reads it from a private option file that lives only
//!   while the check runs; one a killed check left is swept at the next
//!   change and engine start.
//! - **A change is checked and rolled back** ([`apply`]); MySQL must be
//!   running. The previous hash comes back byte for byte.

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

/// How long one `mysql` run may take.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
/// The only authentication plugin a previous password is put back for: the
/// 8.4 default, and the one the initialization gives `root@127.0.0.1`.
const PLUGIN: &str = "caching_sha2_password";

/// Whether 127.0.0.1 asks for `root`'s password, and on which datadir it
/// was set. `{}` (or no file) is no password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MysqlAuth {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    password: bool,
    /// The `server-uuid` of the datadir the password was set on.
    #[serde(skip_serializing_if = "Option::is_none")]
    datadir: Option<String>,
}

/// `<data>/state/mysql-auth.json`
pub(crate) fn store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("mysql-auth.json")
}

fn load(paths: &Paths) -> Result<MysqlAuth> {
    service_settings::read_store(&store_path(paths))
}

/// Removes the flag: a datadir built from scratch has no password.
pub(crate) fn forget(paths: &Paths) -> Result<()> {
    service_settings::restore_store(&store_path(paths), None)
}

/// The datadir's identity: the `server-uuid` MySQL writes to `auto.cnf`
/// when it first runs on it, and a new datadir gets a new one. `None`
/// before the first run.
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

/// Whether the stored flag counts for the datadir on disk.
fn password_set(paths: &Paths) -> Result<bool> {
    let stored = load(paths)?;
    Ok(stored.password && stored.datadir.is_some() && stored.datadir == datadir_id(paths)?)
}

/// The stored choice as it applies to the datadir on disk, and whether a
/// change can be made here.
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

/// `text` as a single-quoted SQL string. The session runs with an empty
/// `sql_mode`, so `\` escapes as well as `'`.
fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

/// `text` as a double-quoted MySQL option-file value.
fn option_value(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `root@127.0.0.1`'s stored hash in hex; empty for no password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Auth {
    hex: String,
}

/// The server operations a change needs. [`Client`] is the real one;
/// tests use a fake, or wrap the real one.
pub(crate) trait Server {
    /// `root@127.0.0.1`'s current hash; refused unless it can be put back.
    fn auth(&self) -> Result<Auth>;
    /// Puts back a hash [`Server::auth`] read.
    fn restore(&self, auth: &Auth) -> Result<()>;
    /// Gives `root@127.0.0.1` this password, or none.
    fn set_password(&self, password: Option<&Password>) -> Result<()>;
    /// Logs in as `root` on 127.0.0.1, with `password` or none.
    fn tcp_login(&self, password: Option<&Password>) -> Result<Login>;
    /// Whether the X plugin is active, read over the private socket.
    fn x_protocol_active(&self) -> Result<bool>;
}

/// The runtime's own `mysql`, run as the user with a cleared environment.
pub(crate) struct Client {
    program: PathBuf,
    /// The generated `mysql.cnf`, whose `[client]` names the socket.
    defaults: PathBuf,
    port: u16,
    /// The private run folder: `HOME` (so no `~/.mylogin.cnf` is read) and
    /// the check's option file.
    run: PathBuf,
}

impl Client {
    /// The selected MySQL of this profile on its fixed port.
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

    /// The MySQL runtime at `root` serving `paths` on `port`.
    pub(crate) fn on(paths: &Paths, root: &Path, port: u16) -> Self {
        Self {
            program: root.join("bin").join("mysql"),
            defaults: config::mysql_cnf_path(paths),
            port,
            run: paths.run_dir(),
        }
    }

    /// `mysql` reading only `defaults` (it must be the first argument),
    /// in batch mode without column names.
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

    /// Runs `sql` over the socket as `root@localhost`, which has no
    /// password. The session's statements stay out of the binary log, and
    /// a failure shows only MySQL's error code, because its message may
    /// quote the statement.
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

    /// The `[client]` file for one login on 127.0.0.1, created new and
    /// private, and removed when the returned guard drops.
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

/// Removes the check's option file on every path.
struct CheckFile(PathBuf);

/// Removes the check files a killed check left in the run folder, since
/// one may hold a password. Only regular files go; a link of that name is
/// left, and its target never read. Best effort: a check file that stays
/// is removed by the next sweep.
pub(crate) fn sweep_check_files(paths: &Paths) {
    let Ok(entries) = fs::read_dir(paths.run_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("mysql-check-")
            && name.ends_with(".cnf")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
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
    /// Runs one read-only query over the socket as `root@localhost` and
    /// returns what it printed.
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

/// The last line a failed run printed, or a note that it printed nothing.
fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("(no output)")
        .to_owned()
}

/// `ERROR <code>` from a failed run, and nothing else it said.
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

/// The one row `auth` reads: `<plugin>\t<hex>`. Anything but our plugin
/// and an even run of hex digits is refused before a change, because it
/// could not be put back.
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

/// [`apply`] on the profile's selected MySQL, refused unless it is
/// `Running` under the engine. The window calls it under the engine gate;
/// the CLI has no cross-process gate, as `ck apply`.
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

/// Changes `root@127.0.0.1`'s password and keeps the change only when its
/// check passes.
///
/// 1. Reads the datadir's id, snapshots the store's exact bytes and keeps
///    the account's hash.
/// 2. Sets the password, then writes the store; a clear writes the store
///    first, so it never claims a password the account no longer has.
/// 3. The check: with a set, the new password logs in on 127.0.0.1 and no
///    password is refused; with a clear, no password logs in.
///
/// A set is refused before step 1's snapshot while the X plugin is active.
///
/// On any failure from step 2 on, the store's bytes (unless another change
/// wrote it meanwhile) and the previous hash come back: after a failed set
/// the store first, after a failed clear the hash first, and the store only
/// once the hash is back. The error says why, then quotes the service's
/// last log lines.
pub(crate) fn apply(paths: &Paths, server: &impl Server, change: &Change) -> Result<()> {
    sweep_check_files(paths);
    let Some(datadir) = datadir_id(paths)? else {
        return Err(Error::Internal(
            "MySQL's datadir has no server id yet: start MySQL once, then set the password"
                .to_owned(),
        ));
    };
    // A server started before `mysqlx = OFF` was in its config still serves
    // the X protocol, whose socket lets anyone on the computer in as
    // `root@localhost`, so a password on 127.0.0.1 would protect nothing.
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
        // The account first: the store claims the old password again only
        // once the account has it back.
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

/// [`apply`]'s steps 2 and 3; `written` gets the store's bytes once this
/// change wrote it.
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
    // The store claims a password only while the account has one: a set
    // changes the account first, a clear the store first.
    if password.is_some() {
        server.set_password(password)?;
    }
    let store = store_path(paths);
    // Recorded before the write, so a write that failed halfway is still
    // put back.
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

        // Set on this datadir: it counts, and only the flag and the id are
        // stored.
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

        // A rebuilt datadir has a new id, so the flag no longer counts; one
        // with no id yet, or a flag without one, never counts.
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

    /// A server in memory: the account's hash, and a login check that
    /// fails on request.
    struct Fake {
        hex: RefCell<String>,
        broken_check: bool,
        /// The store's text each time the account changed.
        store: PathBuf,
        seen: RefCell<Vec<String>>,
        /// The store's text each time a hash was put back.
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
        // A check file a killed check left behind is swept; a link of that
        // name and anything else in the run folder is not.
        let run = paths.run_dir();
        layout::ensure_private_dir(&run).unwrap();
        let stale = run.join("mysql-check-0123456789abcdef.cnf");
        fs::write(&stale, "password = \"left\"\n").unwrap();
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
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine\n");
        assert!(other.is_file());

        let fake = Fake::new(&paths, "", false);
        apply(&paths, &fake, &set()).unwrap();
        assert!(status(&paths).unwrap().password);
        // A set changes the account before the store claims it; a clear
        // stops claiming it before the account changes.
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

        // A failed clear puts the hash back before the store claims it
        // again; when the hash cannot come back, the store claims nothing.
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
        // A clear is not refused.
        apply(&paths, &fake, &Change::Clear).unwrap();
    }
}
