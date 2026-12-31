//! PostgreSQL's optional password for `postgres` on 127.0.0.1 (Unix; the
//! window's PostgreSQL settings and `ck postgresql password`).
//!
//! - **Only TCP asks for it.** The private socket stays `trust`, so the
//!   app, the terminal commands and the stop need no password
//!   ([`config::render_postgresql_hba`]).
//! - **The password is never stored.** `state/postgresql-settings.json`
//!   holds only the flag; PostgreSQL holds only the `SCRAM-SHA-256`
//!   verifier, which is computed here ([`scram_verifier`]) and sent as SQL
//!   on stdin to the runtime's own `psql` over the private socket, with a
//!   cleared environment and a time bound. The password itself reaches no
//!   argument, log, error or server: it is used only by the login check,
//!   as `PGPASSWORD` in that one child's environment.
//! - **A change applies by a reload, with a check and rollback**
//!   ([`apply`]); a fresh cluster clears the flag
//!   (`config::ensure_postgresql_initialized`).

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{KeyInit as _, Mac as _};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::branding;
use crate::config;
use crate::error::{Error, Result, escape_untrusted};
use crate::install;
use crate::ipc::protocol::ServiceStatus;
use crate::paths::Paths;
use crate::ports;
use crate::service::restart::{self, Session};
use crate::service::{ServiceId, ServiceState};
use crate::service_settings::{self, Invalid, PostgresqlSettings};
use crate::supervisor::registry;

/// The shortest password taken.
pub const MIN_LEN: usize = 8;
/// The longest password taken.
pub const MAX_LEN: usize = 128;
/// The length of a generated password: about 143 bits.
const GENERATED_LEN: usize = 24;
/// PostgreSQL's own default (`scram_iterations`).
const ITERATIONS: u32 = 4096;
/// PostgreSQL's own salt length (`SCRAM_DEFAULT_SALT_LEN`).
const SALT_LEN: usize = 16;
/// How long one `psql` run may take.
const PSQL_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a reload may take to reach new logins: `pg_reload_conf()` only
/// signals the server.
const RELOAD_WAIT: Duration = Duration::from_secs(10);
/// How often the check tries a login while it waits for the reload.
const RELOAD_POLL: Duration = Duration::from_millis(100);

/// A password that follows the rule: 8 to 128 printable ASCII characters,
/// no space. Printable ASCII is what SCRAM's SASLprep leaves unchanged, so
/// the verifier computed here matches the one every client computes. It
/// never prints itself.
pub struct Password(String);

impl Password {
    pub fn new(text: String) -> std::result::Result<Self, Invalid> {
        let len = text.chars().count();
        if !(MIN_LEN..=MAX_LEN).contains(&len) {
            return Err(Invalid::new(
                "password",
                format!("it must be {MIN_LEN} to {MAX_LEN} characters long"),
            ));
        }
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Invalid::new(
                "password",
                "it may hold only letters, digits and printable ASCII symbols, with no spaces",
            ));
        }
        Ok(Self(text))
    }

    /// A new random password of letters and digits, which every `.env`
    /// file and connection URL takes as it is.
    pub fn generate() -> Result<Self> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        // The largest multiple of the alphabet's size below 256: a byte at
        // or above it is skipped, so every character is equally likely.
        const LIMIT: u8 = (256 / ALPHABET.len() * ALPHABET.len()) as u8;
        let mut text = String::with_capacity(GENERATED_LEN);
        while text.len() < GENERATED_LEN {
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes)
                .map_err(|e| Error::Internal(format!("no OS randomness for a password: {e}")))?;
            for byte in bytes.into_iter().filter(|byte| *byte < LIMIT) {
                if text.len() == GENERATED_LEN {
                    break;
                }
                text.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
            }
        }
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

/// What a change asks for.
#[derive(Debug)]
pub enum Change {
    /// 127.0.0.1 asks for this password.
    Set(Password),
    /// 127.0.0.1 asks for none, and `postgres` has none.
    Clear,
}

/// The password choice, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasswordStatus {
    /// Whether 127.0.0.1 asks for a password.
    pub password: bool,
    /// Why a password cannot be set or removed on this computer; `None`
    /// when it can.
    pub unavailable: Option<String>,
}

/// The stored choice, and whether a change can be made here.
pub fn status(paths: &Paths) -> Result<PasswordStatus> {
    let password = service_settings::load_postgresql(paths)?.password;
    let unavailable = if cfg!(unix) {
        socket_host(paths, ports::POSTGRESQL)?.err()
    } else {
        Some(not_supported())
    };
    Ok(PasswordStatus {
        password,
        unavailable,
    })
}

fn not_supported() -> String {
    "PostgreSQL is not supported on this OS yet".to_owned()
}

/// The private socket's folder, which `psql` takes as its host, or why
/// there is none: the change needs it, because only the socket reaches the
/// server without the password.
fn socket_host(paths: &Paths, port: u16) -> Result<std::result::Result<PathBuf, String>> {
    let Some(run) = config::postgresql_socket_dir(paths, port)? else {
        return Ok(Err(
            "the data folder's path is too long for PostgreSQL's private socket, \
             which a password change needs"
                .to_owned(),
        ));
    };
    // libpq reads a comma in a host as a list of hosts.
    if run.to_string_lossy().contains(',') {
        return Ok(Err(
            "the data folder's path holds a comma, so PostgreSQL's clients cannot \
             reach its private socket, which a password change needs"
                .to_owned(),
        ));
    }
    Ok(Ok(run))
}

/// The `SCRAM-SHA-256$<iterations>:<salt>$<StoredKey>:<ServerKey>` verifier
/// PostgreSQL stores for `password` (RFC 5802 and 7677):
/// `SaltedPassword = PBKDF2-HMAC-SHA-256(password, salt, iterations)`,
/// `StoredKey = SHA-256(HMAC(SaltedPassword, "Client Key"))` and
/// `ServerKey = HMAC(SaltedPassword, "Server Key")`, each in base64.
pub fn scram_verifier(password: &str, salt: &[u8], iterations: u32) -> String {
    let mut salted = [0_u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut salted);
    let hmac = |message: &[u8]| {
        let mut mac =
            hmac::Hmac::<Sha256>::new_from_slice(&salted).expect("HMAC takes a key of any length");
        mac.update(message);
        mac.finalize().into_bytes()
    };
    let stored = Sha256::digest(hmac(b"Client Key"));
    let server = hmac(b"Server Key");
    format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        BASE64.encode(salt),
        BASE64.encode(stored),
        BASE64.encode(server)
    )
}

/// [`scram_verifier`] with a fresh random salt.
fn new_verifier(password: &Password) -> Result<String> {
    let mut salt = [0; SALT_LEN];
    getrandom::fill(&mut salt)
        .map_err(|e| Error::Internal(format!("no OS randomness for the password's salt: {e}")))?;
    Ok(scram_verifier(password.as_str(), &salt, ITERATIONS))
}

/// A stored verifier this module may put back in SQL: SCRAM or MD5 text
/// only, so it can never end the quoted literal it goes in.
fn restorable(verifier: &str) -> bool {
    !verifier.is_empty()
        && verifier.len() <= 1024
        && verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+/=$:-".contains(&byte))
}

/// What a login on 127.0.0.1 did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Accepted,
    /// Refused for its password: none given, or a wrong one.
    Refused,
}

/// The server operations a change needs. [`Psql`] is the real one; tests
/// use a fake.
pub trait Server {
    /// The `postgres` role's stored verifier; `None` for no password.
    fn verifier(&self) -> Result<Option<String>>;
    /// Stores `verifier` for `postgres`, or no password for `None`.
    fn set_verifier(&self, verifier: Option<&str>) -> Result<()>;
    /// Asks the server to read its config files again.
    fn reload(&self) -> Result<()>;
    /// The errors `pg_hba_file_rules` reports for the file on disk.
    fn hba_errors(&self) -> Result<Vec<String>>;
    /// Logs in as `postgres` on 127.0.0.1, with `password` or none.
    fn tcp_login(&self, password: Option<&Password>) -> Result<Login>;
}

/// The runtime's own `psql`, run as the user with a cleared environment.
pub struct Psql {
    program: PathBuf,
    socket: PathBuf,
    port: u16,
    /// A file that does not exist, so libpq never reads the user's
    /// `~/.pgpass`.
    no_passfile: PathBuf,
}

impl Psql {
    /// The selected PostgreSQL of this profile on its fixed port.
    pub fn for_profile(paths: &Paths) -> Result<Self> {
        if !cfg!(unix) {
            return Err(Error::Internal(not_supported()));
        }
        let installed = install::installed(paths)?;
        let Some(postgresql) = registry::selected(paths, &installed, "postgresql")? else {
            return Err(Error::Internal("PostgreSQL is not installed".to_owned()));
        };
        Self::on(
            paths,
            &paths.runtime_dir(&postgresql.name, &postgresql.version),
            ports::POSTGRESQL,
        )
    }

    /// The PostgreSQL runtime at `root` serving `paths` on `port`.
    pub(crate) fn on(paths: &Paths, root: &Path, port: u16) -> Result<Self> {
        let socket = socket_host(paths, port)?.map_err(|why| {
            Error::Internal(format!("A PostgreSQL password cannot be set here: {why}"))
        })?;
        Ok(Self {
            program: root.join("bin").join("psql"),
            socket,
            port,
            no_passfile: paths.run_dir().join("no-pgpass"),
        })
    }

    /// `psql` quiet, unaligned and without headers, never prompting,
    /// reading no `.psqlrc`, stopping at the first error.
    fn command(&self, host: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("PGPASSFILE", &self.no_passfile)
            .env("PGSSLMODE", "disable")
            .env("PGGSSENCMODE", "disable")
            .env("PGCONNECT_TIMEOUT", "5")
            .args(["-X", "-q", "-w", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
            .arg("-h")
            .arg(host)
            .arg("-p")
            .arg(self.port.to_string())
            .args(["-U", "postgres", "-d", "postgres"])
            .stdin(Stdio::null());
        command
    }

    /// One query over the private socket; its output, trimmed.
    fn query(&self, sql: &str) -> Result<String> {
        let mut command = self.command(&self.socket);
        command.arg("-c").arg(sql);
        let output = config::run_bounded_within(command, "run", &self.program, PSQL_TIMEOUT)?;
        if !output.status.success() {
            return Err(Error::Internal(format!(
                "PostgreSQL did not answer on its private socket: {}",
                failure_line(&output.stderr, &[])
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

impl Server for Psql {
    fn verifier(&self) -> Result<Option<String>> {
        let stored = self.query("SELECT rolpassword FROM pg_authid WHERE rolname = 'postgres'")?;
        if stored.is_empty() {
            return Ok(None);
        }
        if !restorable(&stored) {
            return Err(Error::Internal(format!(
                "the postgres role's current password is stored in a form {} cannot put \
                 back, so nothing was changed",
                branding::DISPLAY_NAME
            )));
        }
        Ok(Some(stored))
    }

    fn set_verifier(&self, verifier: Option<&str>) -> Result<()> {
        let value = match verifier {
            Some(verifier) if restorable(verifier) => format!("'{verifier}'"),
            Some(_) => {
                return Err(Error::Internal(
                    "the password verifier is not in a form PostgreSQL stores".to_owned(),
                ));
            }
            None => "NULL".to_owned(),
        };
        // This session logs no statement text, failed ones included, so the
        // verifier stays out of the server log even when the user's own
        // settings log statements.
        let sql = format!(
            "SET log_statement = 'none';\n\
             SET log_min_error_statement = 'panic';\n\
             SET log_min_duration_statement = -1;\n\
             SET log_min_duration_sample = -1;\n\
             SET log_transaction_sample_rate = 0;\n\
             ALTER ROLE postgres PASSWORD {value};\n"
        );
        let mut command = self.command(&self.socket);
        command.args(["-f", "-"]);
        let output = config::run_bounded_with_input(
            command,
            sql.into_bytes(),
            "run",
            &self.program,
            PSQL_TIMEOUT,
        )?;
        if output.status.success() {
            return Ok(());
        }
        Err(Error::Internal(format!(
            "PostgreSQL did not take the password: {}",
            failure_line(&output.stderr, &[verifier.unwrap_or_default()])
        )))
    }

    fn reload(&self) -> Result<()> {
        match self.query("SELECT pg_reload_conf()")?.as_str() {
            "t" => Ok(()),
            other => Err(Error::Internal(format!(
                "PostgreSQL did not reload its config: {}",
                escape_untrusted(other)
            ))),
        }
    }

    fn hba_errors(&self) -> Result<Vec<String>> {
        let errors = self.query(
            "SELECT coalesce('line ' || line_number || ': ', '') || error \
             FROM pg_hba_file_rules WHERE error IS NOT NULL ORDER BY rule_number",
        )?;
        Ok(errors
            .lines()
            .map(|line| escape_untrusted(line.trim()))
            .collect())
    }

    fn tcp_login(&self, password: Option<&Password>) -> Result<Login> {
        let mut command = self.command(Path::new("127.0.0.1"));
        command.args(["-c", "SELECT 1"]);
        if let Some(password) = password {
            command.env("PGPASSWORD", password.as_str());
        }
        let output = config::run_bounded_within(command, "run", &self.program, PSQL_TIMEOUT)?;
        if output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "1" {
            return Ok(Login::Accepted);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("no password supplied")
            || stderr.contains("password authentication failed")
        {
            return Ok(Login::Refused);
        }
        Err(Error::Internal(format!(
            "a login on 127.0.0.1:{} failed: {}",
            self.port,
            failure_line(&output.stderr, &[])
        )))
    }
}

/// The line of a failed `psql` run that says why, escaped. A line that
/// names any of `secrets`, or any verifier, is not shown.
fn failure_line(stderr: &[u8], secrets: &[&str]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find(|line| line.contains("ERROR:") || line.contains("FATAL:") || line.contains("error:"))
        .or_else(|| text.lines().rfind(|line| !line.trim().is_empty()));
    match line {
        None => "(no output)".to_owned(),
        Some(line)
            if line.contains("SCRAM-SHA-256")
                || secrets
                    .iter()
                    .any(|secret| !secret.is_empty() && line.contains(secret)) =>
        {
            "(the message names the password verifier, so it is not shown)".to_owned()
        }
        Some(line) => escape_untrusted(line.trim()),
    }
}

/// [`apply`] on the profile's selected PostgreSQL, refused unless it is
/// `Running` under the engine: the change needs the server. The window
/// calls it under the engine gate; the CLI has no cross-process gate, as
/// `ck apply`. A kept change then reaches Adminer's server block
/// ([`restart::refresh_adminer`]).
pub async fn apply_running<S: Session + ?Sized>(
    session: &mut S,
    paths: &Paths,
    change: &Change,
) -> Result<()> {
    let server = Psql::for_profile(paths)?;
    let running =
        session
            .status()
            .await?
            .unwrap_or_default()
            .iter()
            .any(|status: &ServiceStatus| {
                status.id.as_str() == "postgresql" && status.state == ServiceState::Running
            });
    if !running {
        return Err(Error::Internal(
            "PostgreSQL is not running: start it, then change the password again".to_owned(),
        ));
    }
    apply(paths, &server, change, RELOAD_WAIT)?;
    // Adminer's server block carries the login mode, so it asks for the
    // password exactly while PostgreSQL does.
    restart::refresh_adminer(session, paths)
        .await
        .map_err(|error| {
            Error::Internal(format!(
                "The password change is in place, but Adminer did not take it: {error}. \
                 Apply changes & restart brings it in."
            ))
        })
}

/// Changes the password and keeps the change only when its check passes.
///
/// 1. Snapshots the store's exact bytes and keeps the role's verifier.
/// 2. Set: stores the new verifier, so it is in place before 127.0.0.1
///    asks for it.
/// 3. Writes the store and `pg_hba.conf`, then reloads.
/// 4. The check: `pg_hba_file_rules` reports no error; a login on
///    127.0.0.1 without a password is refused (set) or accepted (clear)
///    within `wait`, since the reload is asynchronous; and with a set, the
///    new password logs in.
/// 5. Clear: removes the role's password, once 127.0.0.1 no longer asks
///    for it.
///
/// On any failure from step 2 on, the previous state comes back: the
/// store's exact bytes (unless another change wrote it meanwhile),
/// `pg_hba.conf` from them, a reload and the old verifier. The error says
/// why, then quotes the service's last log lines.
pub(crate) fn apply(
    paths: &Paths,
    server: &impl Server,
    change: &Change,
    wait: Duration,
) -> Result<()> {
    let store = service_settings::postgresql_store_path(paths);
    let before = service_settings::snapshot_store(&store)?;
    let old = server.verifier()?;
    let new = match change {
        Change::Set(password) => Some(new_verifier(password)?),
        Change::Clear => None,
    };
    let mut written = None;
    let outcome = change_and_check(paths, server, change, new.as_deref(), wait, &mut written);
    let Err(reason) = outcome else {
        return Ok(());
    };
    let problems = roll_back(paths, server, &store, before, written, old.as_deref());
    let mut message = if problems.is_empty() {
        format!("The PostgreSQL password was not changed, so the previous login is back: {reason}")
    } else {
        format!(
            "The PostgreSQL password was not changed ({reason}), and the previous login could \
             not all be put back: {}",
            problems.join("; ")
        )
    };
    if let Some(log) = restart::log_tail(paths, &ServiceId::new("postgresql")?) {
        message.push('\n');
        message.push_str(&log);
    }
    Err(Error::Internal(message))
}

/// [`apply`]'s steps 2 to 5; `written` gets the store's bytes once this
/// change wrote it.
fn change_and_check(
    paths: &Paths,
    server: &impl Server,
    change: &Change,
    verifier: Option<&str>,
    wait: Duration,
    written: &mut Option<Option<Vec<u8>>>,
) -> Result<()> {
    let password = matches!(change, Change::Set(_));
    if password {
        server.set_verifier(verifier)?;
    }
    let store = service_settings::postgresql_store_path(paths);
    // Recorded before the write, so a write that failed halfway is still
    // put back.
    *written = Some(None);
    service_settings::save_postgresql(paths, PostgresqlSettings { password })?;
    *written = Some(service_settings::snapshot_store(&store)?);
    config::write_postgresql_hba(paths, password)?;
    server.reload()?;

    let errors = server.hba_errors()?;
    if !errors.is_empty() {
        return Err(Error::Internal(format!(
            "PostgreSQL refused pg_hba.conf: {}",
            errors.join("; ")
        )));
    }
    let (want, what) = match change {
        Change::Set(_) => (Login::Refused, "still logs in without a password"),
        Change::Clear => (Login::Accepted, "still asks for a password"),
    };
    let deadline = Instant::now() + wait;
    while server.tcp_login(None)? != want {
        if Instant::now() >= deadline {
            return Err(Error::Internal(format!(
                "127.0.0.1 {what} after the reload"
            )));
        }
        std::thread::sleep(RELOAD_POLL);
    }
    match change {
        Change::Set(password) => match server.tcp_login(Some(password))? {
            Login::Accepted => Ok(()),
            Login::Refused => Err(Error::Internal(
                "127.0.0.1 refused the new password".to_owned(),
            )),
        },
        Change::Clear => server.set_verifier(None),
    }
}

/// Puts back the previous login: the store's bytes (only while it holds
/// what this change wrote; another change's store is left), `pg_hba.conf`
/// from the store as it then is, a reload, and the old verifier. Each step
/// is tried whatever the one before did; what failed is returned.
fn roll_back(
    paths: &Paths,
    server: &impl Server,
    store: &Path,
    before: Option<Vec<u8>>,
    written: Option<Option<Vec<u8>>>,
    old: Option<&str>,
) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(written) = written {
        let now = service_settings::snapshot_store(store);
        match now {
            Ok(now) if written.is_none() || now == written => {
                if let Err(error) = service_settings::restore_store(store, before) {
                    problems.push(format!("the settings could not be put back: {error}"));
                }
            }
            Ok(_) => problems.push("the settings were changed meanwhile; not restored".to_owned()),
            Err(error) => problems.push(format!("the settings could not be read: {error}")),
        }
    }
    let hba = service_settings::load_postgresql(paths)
        .and_then(|settings| config::write_postgresql_hba(paths, settings.password));
    if let Err(error) = hba {
        problems.push(format!("pg_hba.conf could not be put back: {error}"));
    }
    if let Err(error) = server.reload() {
        problems.push(format!("the reload failed: {error}"));
    }
    if let Err(error) = server.set_verifier(old) {
        problems.push(format!(
            "the previous password could not be put back: {error}"
        ));
    }
    problems
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    #[test]
    fn the_password_rule_takes_printable_ascii_without_spaces() {
        let refused = |text: &str| Password::new(text.to_owned()).is_err();
        assert!(!refused("12345678"));
        assert!(!refused(&"x".repeat(MAX_LEN)));
        assert!(!refused("p@ss'w\"o;r\\d$`{}~"));
        for text in [
            "1234567",
            &"x".repeat(MAX_LEN + 1),
            "with space",
            "tab\there1",
            "line\nbreak",
            "naïve-pass",
            "",
        ] {
            assert!(refused(text), "{text:?} was taken");
        }
        // The reason never quotes the password.
        let error = Password::new("secret value".to_owned()).err().unwrap();
        assert!(!error.to_string().contains("secret"), "{error}");
        assert_eq!(
            format!("{:?}", Password::new("12345678".to_owned()).unwrap()),
            "Password(..)"
        );

        let generated = Password::generate().unwrap();
        assert_eq!(generated.as_str().len(), GENERATED_LEN);
        assert!(
            generated
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        );
        assert!(Password::new(generated.as_str().to_owned()).is_ok());
    }

    /// RFC 7677's example: user `user`, password `pencil`, salt
    /// `W22ZaJ0SNY7soEsUEjb6gQ==`, 4096 iterations. The expected verifier
    /// was computed independently with Python's standard library
    /// (`hashlib.pbkdf2_hmac("sha256", b"pencil", salt, 4096, 32)`, then
    /// `hmac.new(salted, b"Client Key", sha256)` hashed with SHA-256 for
    /// the StoredKey and `hmac.new(salted, b"Server Key", sha256)` for the
    /// ServerKey). The RFC's own exchange then checks both keys as a server
    /// does: the client proof recovers the StoredKey, and the ServerKey
    /// signs the RFC's server signature.
    #[test]
    fn the_verifier_matches_rfc_7677() {
        let salt = BASE64.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let verifier = scram_verifier("pencil", &salt, 4096);
        assert_eq!(
            verifier,
            "SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==$\
             WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=:\
             wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="
        );

        let (_, keys) = verifier.rsplit_once('$').unwrap();
        let (stored, server) = keys.split_once(':').unwrap();
        let stored = BASE64.decode(stored).unwrap();
        let server = BASE64.decode(server).unwrap();
        let auth_message = "n=user,r=rOprNGfwEbeRWgbNEkqO,\
             r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
             s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,\
             c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let sign = |key: &[u8]| {
            let mut mac = hmac::Hmac::<Sha256>::new_from_slice(key).unwrap();
            mac.update(auth_message.as_bytes());
            mac.finalize().into_bytes()
        };
        let proof = BASE64
            .decode("dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=")
            .unwrap();
        let client_key: Vec<u8> = proof
            .iter()
            .zip(sign(&stored))
            .map(|(a, b)| a ^ b)
            .collect();
        assert_eq!(Sha256::digest(&client_key).as_slice(), stored.as_slice());
        assert_eq!(
            BASE64.encode(sign(&server)),
            "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="
        );

        // Each password gets its own salt.
        let password = Password::new("pencil-pencil".to_owned()).unwrap();
        let first = new_verifier(&password).unwrap();
        assert!(restorable(&first), "{first}");
        assert_ne!(first, new_verifier(&password).unwrap());
        assert!(!restorable("SCRAM-SHA-256$4096:a$b:c'; DROP ROLE x; --"));
    }

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        (root, paths)
    }

    #[test]
    fn the_store_holds_only_the_flag_and_refuses_unknown_fields() {
        let (_root, paths) = profile("pg-store");
        assert!(!service_settings::load_postgresql(&paths).unwrap().password);
        let path = service_settings::postgresql_store_path(&paths);
        service_settings::save_postgresql(&paths, PostgresqlSettings { password: true }).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"password\":true}\n");
        service_settings::save_postgresql(&paths, PostgresqlSettings::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
        for text in [
            r#"{"password":true,"secret":"pencil"}"#,
            r#"{"password":"pencil"}"#,
        ] {
            fs::write(&path, text).unwrap();
            let error = service_settings::load_postgresql(&paths).unwrap_err();
            assert!(
                error.to_string().contains(&path.display().to_string()),
                "{text}: {error}"
            );
        }
    }

    /// A server in memory: the role's verifier, the calls it received, and
    /// an hba check that fails on request. 127.0.0.1 asks for a password
    /// while the `pg_hba.conf` on disk says so.
    struct Fake {
        verifier: RefCell<Option<String>>,
        calls: RefCell<Vec<&'static str>>,
        hba_error: bool,
        hba: PathBuf,
    }

    impl Server for Fake {
        fn verifier(&self) -> Result<Option<String>> {
            Ok(self.verifier.borrow().clone())
        }
        fn set_verifier(&self, verifier: Option<&str>) -> Result<()> {
            self.calls.borrow_mut().push("set_verifier");
            *self.verifier.borrow_mut() = verifier.map(str::to_owned);
            Ok(())
        }
        fn reload(&self) -> Result<()> {
            self.calls.borrow_mut().push("reload");
            Ok(())
        }
        fn hba_errors(&self) -> Result<Vec<String>> {
            Ok(if self.hba_error {
                vec!["line 7: invalid authentication method".to_owned()]
            } else {
                Vec::new()
            })
        }
        fn tcp_login(&self, password: Option<&Password>) -> Result<Login> {
            self.calls.borrow_mut().push("tcp_login");
            let asks = fs::read_to_string(&self.hba)
                .unwrap()
                .contains("scram-sha-256");
            Ok(match password {
                None if asks => Login::Refused,
                _ => Login::Accepted,
            })
        }
    }

    #[test]
    fn a_failed_check_puts_back_the_exact_bytes_and_the_old_verifier() {
        let (_root, paths) = profile("pg-rollback");
        let store = service_settings::postgresql_store_path(&paths);
        let hba = config::postgresql_hba_path(&paths);
        let old = "SCRAM-SHA-256$4096:c2FsdA==$c3RvcmVk:c2VydmVy";
        let set = || Change::Set(Password::new("pencil-pencil".to_owned()).unwrap());

        // (the store's bytes before, the role's verifier, the change)
        let cases = [
            (None, None, set()),
            (Some(&b"{ \"password\" : true }\n"[..]), Some(old), set()),
            (Some(&b"{\"password\":true}"[..]), Some(old), Change::Clear),
        ];
        for (before, verifier, change) in cases {
            match before {
                Some(bytes) => {
                    layout_ready(&paths);
                    fs::write(&store, bytes).unwrap();
                }
                None => {
                    let _ = fs::remove_file(&store);
                }
            }
            let fake = Fake {
                verifier: RefCell::new(verifier.map(str::to_owned)),
                calls: RefCell::new(Vec::new()),
                hba_error: true,
                hba: hba.clone(),
            };
            let error = apply(&paths, &fake, &change, Duration::ZERO).unwrap_err();
            let text = error.to_string();
            assert!(
                text.contains("the previous login is back")
                    && text.contains("invalid authentication method"),
                "{text}"
            );
            assert!(!text.contains("pencil-pencil"), "{text}");
            assert_eq!(fs::read(&store).ok().as_deref(), before);
            let was_set = before.is_some();
            assert_eq!(
                fs::read_to_string(&hba).unwrap(),
                config::render_postgresql_hba(was_set)
            );
            assert_eq!(fake.verifier.borrow().as_deref(), verifier);
            assert_eq!(fake.calls.borrow().last(), Some(&"set_verifier"));
            assert_eq!(
                fake.calls
                    .borrow()
                    .iter()
                    .filter(|call| **call == "reload")
                    .count(),
                2
            );
        }

        // The same change passes when the server takes it: the flag is
        // stored, the logins follow it, and a clear removes the password.
        let fake = Fake {
            verifier: RefCell::new(None),
            calls: RefCell::new(Vec::new()),
            hba_error: false,
            hba: hba.clone(),
        };
        apply(&paths, &fake, &set(), Duration::ZERO).unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap(), "{\"password\":true}\n");
        assert_eq!(
            fs::read_to_string(&hba).unwrap(),
            config::render_postgresql_hba(true)
        );
        assert!(fake.verifier.borrow().is_some());
        apply(&paths, &fake, &Change::Clear, Duration::ZERO).unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap(), "{}\n");
        assert!(fake.verifier.borrow().is_none());
    }

    fn layout_ready(paths: &Paths) {
        crate::layout::ensure_private_dir(&paths.data).unwrap();
        crate::layout::ensure_private_dir(&paths.state_dir()).unwrap();
    }
}
