//! What a service is: how to start it, where it listens, and how to stop it.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::paths::{DATA_VAR, HOME_VAR};
use crate::service::process::OS_HOME_VAR;
use crate::service::supervise::RestartPolicy;

/// How long a start waits for the port to accept connections, by default.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a stop waits after the graceful step, by default.
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// A service id: `[a-z0-9][a-z0-9-]{0,31}`, and not a Windows device name
/// (`con`, `prn`, `aux`, `nul`, `com0`–`com9`, `lpt0`–`lpt9`).
///
/// It becomes a file name (`run/services/<id>.json`, `logs/services/<id>.log`),
/// so every constructor checks it, including deserialization. Device names are
/// refused on every OS, so a data folder stays portable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServiceId(String);

impl ServiceId {
    /// Checks `id`; [`Error::InvalidServiceId`] when it breaks the pattern.
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        if is_valid_id(&id) {
            Ok(Self(id))
        } else {
            Err(Error::InvalidServiceId(id))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `[a-z0-9][a-z0-9-]{0,31}`, and not a device name. Every allowed byte is
/// ASCII, so any other character fails the byte checks.
fn is_valid_id(id: &str) -> bool {
    let Some((first, rest)) = id.as_bytes().split_first() else {
        return false;
    };
    rest.len() <= 31
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && rest
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && !is_windows_device_name(id)
}

/// Windows reserves these names for devices, so they are refused on every OS to
/// keep record and log file names portable. An id is already lower case, so
/// the comparison needs no case folding.
fn is_windows_device_name(id: &str) -> bool {
    match id.as_bytes() {
        b"con" | b"prn" | b"aux" | b"nul" => true,
        [b'c', b'o', b'm', digit] | [b'l', b'p', b't', digit] => digit.is_ascii_digit(),
        _ => false,
    }
}

impl TryFrom<String> for ServiceId {
    type Error = Error;

    fn try_from(id: String) -> Result<Self> {
        Self::new(id)
    }
}

impl From<ServiceId> for String {
    fn from(id: ServiceId) -> Self {
        id.0
    }
}

impl fmt::Display for ServiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One service the supervisor can run.
///
/// The IPC never carries any of this: requests name a registered `id` only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    pub id: ServiceId,
    /// Absolute path of the program. Never looked up on `PATH`.
    pub program: PathBuf,
    /// Passed as a list, never through a shell.
    pub args: Vec<OsString>,
    /// Added last, after the inherited variables.
    pub env: Vec<(OsString, OsString)>,
    /// The loopback port the service listens on, or 0 for a service with
    /// none, which only [`ReadyCheck::AliveFor`] allows. Checked free before
    /// each start, never changed. Records, adoption and status keep only this
    /// one, 0 meaning none.
    pub port: u16,
    /// Further loopback ports the service listens on, such as a web UI beside
    /// a mail port. Each is checked free before a start and awaited by
    /// readiness, like `port`. Empty for most services.
    pub extra_ports: Vec<u16>,
    /// When a new process counts as started: [`ReadyCheck::Port`] for every
    /// runtime service.
    pub ready: ReadyCheck,
    /// Absolute; the service and its stop command run there. `None` runs
    /// them in the profile's data folder, as every runtime service does.
    pub working_dir: Option<PathBuf>,
    /// Variables copied from the supervisor's own environment, when set
    /// there, after the profile's home and before `env`. Empty for every
    /// runtime service, whose environment stays the cleared one.
    pub inherit_env: Vec<OsString>,
    pub stop: StopMethod,
    /// A protected service is never force-killed: a stop that times out
    /// returns `stop_failed` and leaves it running.
    pub protected: bool,
    /// How long [`ReadyCheck::Port`] waits for the ports.
    pub ready_timeout: Duration,
    pub stop_timeout: Duration,
    /// Restart on crash (D39); [`RestartPolicy::PRODUCTION`] for every real
    /// service.
    pub restart: RestartPolicy,
}

/// When a new service process counts as started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyCheck {
    /// Every port the spec declares accepts a loopback connection within its
    /// `ready_timeout`.
    Port,
    /// The process is still alive after this long, for a service that
    /// declares no port. An exit before then is a failed start.
    AliveFor(Duration),
}

impl ServiceSpec {
    /// The ports the service declares: the primary port, then every extra
    /// port; none for a service whose port is 0.
    pub fn ports(&self) -> impl Iterator<Item = u16> {
        (self.port != 0)
            .then_some(self.port)
            .into_iter()
            .chain(self.extra_ports.iter().copied())
    }

    /// Checks the rules a spec must meet before the manager accepts it.
    ///
    /// The programs (service and stop command) and the working folder are
    /// absolute. A service ready by its ports has a port that is not 0, and
    /// extra ports that differ from each other and from the port; one ready
    /// by staying alive has a window above 0 and no port at all. Each
    /// inherited name is one variable name, and never the home folder or the
    /// test-profile variables, which the profile decides. On Windows the
    /// stop method is a command, because Windows has no signals. Both
    /// timeouts are above 0, and so are the restart policy's first delay and
    /// window. A broken rule gives [`Error::InvalidSpec`].
    pub fn validate(&self) -> Result<()> {
        let reason = if !self.program.is_absolute() {
            format!(
                "the program {} is not an absolute path",
                self.program.display()
            )
        } else if let Some(reason) = self.port_problem() {
            reason
        } else if let Some(dir) = self.working_dir.as_ref().filter(|dir| !dir.is_absolute()) {
            format!(
                "the working folder {} is not an absolute path",
                dir.display()
            )
        } else if let Some(reason) = inherit_problem(&self.inherit_env) {
            reason
        } else if self.ready_timeout.is_zero() {
            "the ready timeout is 0".to_owned()
        } else if self.stop_timeout.is_zero() {
            "the stop timeout is 0".to_owned()
        } else if let Some(reason) = self.restart.problem() {
            reason.to_owned()
        } else {
            match &self.stop {
                StopMethod::Signal(_) if cfg!(windows) => {
                    "Windows has no signals, so it needs a stop command".to_owned()
                }
                StopMethod::Command { program, .. } if !program.is_absolute() => format!(
                    "the stop command {} is not an absolute path",
                    program.display()
                ),
                StopMethod::Signal(_) | StopMethod::Command { .. } => return Ok(()),
            }
        };
        Err(Error::InvalidSpec {
            service: self.id.to_string(),
            reason,
        })
    }

    /// Why the ports do not fit the readiness, if they do not.
    fn port_problem(&self) -> Option<String> {
        match self.ready {
            ReadyCheck::Port if self.port == 0 => Some("the port is 0".to_owned()),
            ReadyCheck::Port => extra_port_problem(self.port, &self.extra_ports),
            ReadyCheck::AliveFor(window) if window.is_zero() => {
                Some("the alive window is 0".to_owned())
            }
            ReadyCheck::AliveFor(_) if self.port != 0 || !self.extra_ports.is_empty() => {
                Some("a service that is ready once it stays alive declares no port".to_owned())
            }
            ReadyCheck::AliveFor(_) => None,
        }
    }
}

/// Why a name cannot be inherited, if one cannot. It must be one variable
/// name. The profile sets the home folder, and a service never sees the
/// test-profile variables (D21), so none of those may come from the
/// supervisor. Windows names ignore case, so the comparison does too.
fn inherit_problem(names: &[OsString]) -> Option<String> {
    names.iter().find_map(|name| {
        let text = name.to_string_lossy();
        if text.is_empty() || text.contains(['=', '\0']) {
            Some(format!("{text:?} is not a variable name to inherit"))
        } else if [OS_HOME_VAR, HOME_VAR, DATA_VAR]
            .iter()
            .any(|reserved| text.eq_ignore_ascii_case(reserved))
        {
            Some(format!(
                "{text} is set by the profile, so it is never inherited"
            ))
        } else {
            None
        }
    })
}

/// Why `extra` cannot sit beside `port`, if it cannot.
fn extra_port_problem(port: u16, extra: &[u16]) -> Option<String> {
    extra.iter().enumerate().find_map(|(index, &extra_port)| {
        if extra_port == 0 {
            Some("an extra port is 0".to_owned())
        } else if extra_port == port {
            Some(format!("the extra port {extra_port} is also the port"))
        } else if extra[..index].contains(&extra_port) {
            Some(format!("the extra port {extra_port} is listed twice"))
        } else {
            None
        }
    })
}

/// The graceful step of a stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopMethod {
    /// Send this signal to the process-group leader. Unix only.
    Signal(StopSignal),
    /// Run this command and wait for the service to exit, as `nginx -s quit`
    /// will be. Any OS.
    ///
    /// Every helper must target the verified instance, owned or adopted, not
    /// a stale pidfile or a bare port.
    Command {
        /// Absolute path, never looked up on `PATH`.
        program: PathBuf,
        args: Vec<OsString>,
    },
}

/// A signal that asks a service to exit. `SIGKILL` is not one: force-killing
/// is the manager's last step, never the graceful one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSignal {
    Term,
    Quit,
    Int,
}

#[cfg(unix)]
impl From<StopSignal> for ck_sys::unix::Signal {
    fn from(signal: StopSignal) -> Self {
        match signal {
            StopSignal::Term => Self::Term,
            StopSignal::Quit => Self::Quit,
            StopSignal::Int => Self::Int,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_ids_follow_the_file_name_pattern() {
        let longest = "a".repeat(32);
        let accepted = [
            "a",
            "0",
            "web",
            "php-8-2",
            "a-",
            longest.as_str(),
            // Only the exact device names are refused.
            "com10",
            "console",
            "nul-1",
            "auxiliary",
        ];
        for id in accepted {
            assert!(ServiceId::new(id).is_ok(), "should accept {id:?}");
        }

        let too_long = "a".repeat(33);
        let numbered_devices = ["com", "lpt"]
            .into_iter()
            .flat_map(|device| (0..=9).map(move |n| format!("{device}{n}")));
        let devices = ["con", "prn", "aux", "nul"]
            .into_iter()
            .map(str::to_owned)
            .chain(numbered_devices);
        let rejected = [
            "",
            "-a",
            "Web",
            "a_b",
            "a.b",
            "a/b",
            "a\\b",
            "..",
            "a b",
            "caf\u{e9}",
            too_long.as_str(),
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(devices);
        for id in rejected {
            assert!(
                matches!(ServiceId::new(id.as_str()), Err(Error::InvalidServiceId(_))),
                "should reject {id:?}"
            );
        }

        assert!(serde_json::from_str::<ServiceId>(r#""../x""#).is_err());
        assert!(serde_json::from_str::<ServiceId>(r#""nul""#).is_err());
    }

    #[test]
    fn extra_ports_are_nonzero_and_distinct() {
        let program = std::env::current_exe().unwrap();
        let spec = |extra_ports: Vec<u16>| ServiceSpec {
            id: ServiceId::new("mail").unwrap(),
            program: program.clone(),
            args: vec![],
            env: vec![],
            port: 40001,
            extra_ports,
            ready: ReadyCheck::Port,
            working_dir: None,
            inherit_env: vec![],
            stop: StopMethod::Command {
                program: program.clone(),
                args: vec![],
            },
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        };
        spec(vec![40002]).validate().unwrap();
        assert_eq!(
            spec(vec![40002]).ports().collect::<Vec<_>>(),
            [40001, 40002]
        );
        for (extra, expected) in [
            (vec![40002, 40002], "40002 is listed twice"),
            (vec![40001], "40001 is also the port"),
            (vec![0], "an extra port is 0"),
        ] {
            assert!(
                matches!(
                    spec(extra.clone()).validate(),
                    Err(Error::InvalidSpec { reason, .. }) if reason.contains(expected)
                ),
                "{extra:?}"
            );
        }
    }

    /// A spec `validate` accepts on every OS, for a test to change.
    fn valid(port: u16, ready: ReadyCheck) -> ServiceSpec {
        let program = std::env::current_exe().unwrap();
        ServiceSpec {
            id: ServiceId::new("startup").unwrap(),
            program: program.clone(),
            args: vec![],
            env: vec![],
            port,
            extra_ports: vec![],
            ready,
            working_dir: None,
            inherit_env: vec![],
            stop: StopMethod::Command {
                program,
                args: vec![],
            },
            protected: false,
            ready_timeout: DEFAULT_READY_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            restart: RestartPolicy::PRODUCTION,
        }
    }

    fn refusal(spec: &ServiceSpec) -> String {
        match spec.validate() {
            Err(Error::InvalidSpec { reason, .. }) => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn port_0_is_legal_only_for_a_service_ready_by_staying_alive() {
        let alive = ReadyCheck::AliveFor(Duration::from_secs(2));
        let portless = valid(0, alive);
        portless.validate().unwrap();
        assert_eq!(portless.ports().count(), 0);

        // Every other service keeps its old refusal.
        assert_eq!(refusal(&valid(0, ReadyCheck::Port)), "the port is 0");
        assert!(refusal(&valid(40001, alive)).contains("declares no port"));
        let with_extra = ServiceSpec {
            extra_ports: vec![40002],
            ..valid(0, alive)
        };
        assert!(refusal(&with_extra).contains("declares no port"));
        assert_eq!(
            refusal(&valid(0, ReadyCheck::AliveFor(Duration::ZERO))),
            "the alive window is 0"
        );
    }

    #[test]
    fn the_working_folder_is_absolute_and_the_profile_keeps_its_variables() {
        let with = |working_dir: Option<PathBuf>, inherit: &[&str]| ServiceSpec {
            working_dir,
            inherit_env: inherit.iter().map(|name| OsString::from(*name)).collect(),
            ..valid(0, ReadyCheck::AliveFor(Duration::from_secs(2)))
        };
        with(Some(std::env::temp_dir()), &["SSH_AUTH_SOCK", "LANG"])
            .validate()
            .unwrap();
        assert!(
            refusal(&with(Some(PathBuf::from("relative")), &[])).contains("not an absolute path")
        );
        // Inheriting any of these would let a test profile's service out.
        for name in [OS_HOME_VAR, HOME_VAR, DATA_VAR, "ck_dev_home"] {
            assert!(
                refusal(&with(None, &[name])).contains("set by the profile"),
                "{name}"
            );
        }
        for name in ["", "A=B", "A\0B"] {
            assert!(
                refusal(&with(None, &[name])).contains("not a variable name"),
                "{name:?}"
            );
        }
    }
}
