//! What a service is: how to start it, where it listens, and how to stop it.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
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
    /// Added after the cleared environment's short allow-list.
    pub env: Vec<(OsString, OsString)>,
    /// The loopback port the service listens on. Checked free before each
    /// start, never changed. Records, adoption and status keep only this one.
    pub port: u16,
    /// Further loopback ports the service listens on, such as a web UI beside
    /// a mail port. Each is checked free before a start and awaited by
    /// readiness, like `port`. Empty for most services.
    pub extra_ports: Vec<u16>,
    pub stop: StopMethod,
    /// A protected service is never force-killed: a stop that times out
    /// returns `stop_failed` and leaves it running.
    pub protected: bool,
    pub ready_timeout: Duration,
    pub stop_timeout: Duration,
    /// Restart on crash (D39); [`RestartPolicy::PRODUCTION`] for every real
    /// service.
    pub restart: RestartPolicy,
}

impl ServiceSpec {
    /// The primary port, then every extra port.
    pub fn ports(&self) -> impl Iterator<Item = u16> {
        std::iter::once(self.port).chain(self.extra_ports.iter().copied())
    }

    /// Checks the rules a spec must meet before the manager accepts it.
    ///
    /// The programs (service and stop command) are absolute, no port is 0, the
    /// extra ports differ from each other and from the port, and on Windows
    /// the stop method is a command, because Windows has no signals. Both
    /// timeouts are above 0, and so are the restart policy's first delay and
    /// window. A broken rule gives [`Error::InvalidSpec`].
    pub fn validate(&self) -> Result<()> {
        let reason = if !self.program.is_absolute() {
            format!(
                "the program {} is not an absolute path",
                self.program.display()
            )
        } else if self.port == 0 {
            "the port is 0".to_owned()
        } else if let Some(reason) = extra_port_problem(self.port, &self.extra_ports) {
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
}
