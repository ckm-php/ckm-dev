//! Processes learned from `ck`, ended by pid only after checking it is the same process.

#[cfg(unix)]
pub use self::unix::Proc;
#[cfg(windows)]
pub use self::windows::Proc;

#[cfg(unix)]
mod unix {
    use ck_core::service::identity::{self, ProcessIdentity};
    use ck_core::service::record::ServiceRecord;
    use ck_sys::unix::{Pid, Signal, signal_process};

    use crate::support::Program;

    /// Pid, start time (and boot id), and same user before signalling.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Proc {
        pid: Pid,
        identity: ProcessIdentity,
    }

    impl Proc {
        /// The program is not compared: macOS may report another hard-link name.
        pub fn observe(pid: u32, _program: Program) -> Option<Self> {
            let pid = Pid::new(pid).ok()?;
            let identity = identity::read(pid).ok()??;
            Some(Self { pid, identity })
        }

        pub fn from_record(record: &ServiceRecord) -> Option<Self> {
            Some(Self {
                pid: Pid::new(record.pid).ok()?,
                identity: record.identity.clone()?,
            })
        }

        pub fn pid(&self) -> u32 {
            self.pid.get()
        }

        pub fn is_alive(&self) -> bool {
            identity::verify(self.pid, &self.identity).is_ok()
        }

        /// Only while identity matches.
        pub fn kill(&self) {
            if self.is_alive() {
                let _ = signal_process(self.pid, Signal::Kill);
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use crate::support::Program;

    /// Windows has no start time here and reuses pids, so kill only a fresh pid.
    #[derive(Debug, Clone)]
    pub struct Proc {
        pid: u32,
        image: String,
    }

    impl Proc {
        pub fn observe(pid: u32, program: Program) -> Option<Self> {
            let image = program.path().file_name()?.to_str()?.to_owned();
            let process = Self { pid, image };
            process.is_alive().then_some(process)
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        pub fn is_alive(&self) -> bool {
            image_of(self.pid).is_some_and(|image| image.eq_ignore_ascii_case(&self.image))
        }

        pub fn kill(&self) {
            if self.is_alive() {
                let _ = Command::new(system_tool("taskkill.exe"))
                    .args(["/PID", &self.pid.to_string(), "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    fn image_of(pid: u32) -> Option<String> {
        let output = Command::new(system_tool("tasklist.exe"))
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        // A match is a CSV row; the "none" notice never starts with a quote.
        let text = String::from_utf8_lossy(&output.stdout);
        let row = text.lines().find(|line| line.starts_with('"'))?;
        let mut fields = row.split(',').map(|field| field.trim_matches('"'));
        let image = fields.next()?;
        let row_pid: u32 = fields.next()?.parse().ok()?;
        (row_pid == pid).then(|| image.to_owned())
    }

    /// Never a `PATH` lookup.
    fn system_tool(tool: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        root.join("System32").join(tool)
    }
}
