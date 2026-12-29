//! Whether the installed app changed under a running window or engine
//! (a deb upgrade). Detected on the client only, because the running
//! supervisor is old code:
//!
//! - [`Upgrade::App`]: this window's own executable was replaced (its
//!   `/proc/self/exe` link ends in ` (deleted)`). It wins over `Engine`:
//!   the reopened app then sees the engine.
//! - [`Upgrade::Engine`]: the engine's `hello` version differs from this
//!   build, or its `/proc/<pid>/exe` link ends in ` (deleted)`.
//!
//! macOS and Windows compare the versions only.

use std::path::PathBuf;

use serde::Serialize;

/// What the kernel appends to `/proc/<pid>/exe` once the file the process
/// started from was replaced or removed.
const REPLACED_SUFFIX: &str = " (deleted)";

/// What changed, for the window's banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Upgrade {
    /// "CK Dev was updated": Restart the engine.
    Engine,
    /// Reopen CK Dev.
    App,
}

/// What [`decide`] looks at, each read by [`detect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed<'a> {
    /// This build's version.
    pub own_version: &'a str,
    /// The running engine's `hello` version; `None` with no engine.
    pub engine_version: Option<&'a str>,
    /// The text of the engine's executable link; `None` when unread.
    pub engine_exe: Option<&'a str>,
    /// The text of this process's executable link; `None` when unread.
    pub app_exe: Option<&'a str>,
}

/// The pure decision.
pub fn decide(observed: &Observed<'_>) -> Option<Upgrade> {
    if observed.app_exe.is_some_and(is_replaced) {
        return Some(Upgrade::App);
    }
    let other_version = observed
        .engine_version
        .is_some_and(|version| version != observed.own_version);
    if other_version || observed.engine_exe.is_some_and(is_replaced) {
        return Some(Upgrade::Engine);
    }
    None
}

/// Reads the links and decides, for an app at `own_version` and the
/// engine that answered `engine` (its `hello` version and pid), if any.
pub fn detect(own_version: &str, engine: Option<(&str, u32)>) -> Option<Upgrade> {
    let engine_exe = engine.and_then(|(_, pid)| engine_link(pid));
    let app_exe = own_link();
    decide(&Observed {
        own_version,
        engine_version: engine.map(|(version, _)| version),
        engine_exe: engine_exe.as_deref(),
        app_exe: app_exe.as_deref(),
    })
}

/// The path a replaced program was started from, which now holds the new
/// file: `link` (this process's executable link) without the kernel's
/// ` (deleted)` suffix. `None` unless the link carries the suffix and the
/// rest is an absolute path.
pub fn replaced_program(link: &str) -> Option<PathBuf> {
    let path = PathBuf::from(link.strip_suffix(REPLACED_SUFFIX)?);
    path.is_absolute().then_some(path)
}

fn is_replaced(link: &str) -> bool {
    link.ends_with(REPLACED_SUFFIX)
}

/// The engine's executable link. Its pid came from its `hello`; the text
/// is only compared, so a reused pid can at worst show a needless banner.
#[cfg(target_os = "linux")]
fn engine_link(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    read_link(
        &std::path::Path::new("/proc")
            .join(pid.to_string())
            .join("exe"),
    )
}

#[cfg(target_os = "linux")]
fn own_link() -> Option<String> {
    read_link(std::path::Path::new("/proc/self/exe"))
}

#[cfg(target_os = "linux")]
fn read_link(path: &std::path::Path) -> Option<String> {
    std::fs::read_link(path)
        .ok()
        .map(|target| target.to_string_lossy().into_owned())
}

/// No `/proc`: the versions alone decide.
#[cfg(not(target_os = "linux"))]
fn engine_link(pid: u32) -> Option<String> {
    let _ = pid;
    None
}

#[cfg(not(target_os = "linux"))]
fn own_link() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "1.0.0";

    fn observed<'a>(
        engine_version: Option<&'a str>,
        engine_exe: Option<&'a str>,
        app_exe: Option<&'a str>,
    ) -> Option<Upgrade> {
        decide(&Observed {
            own_version: OWN,
            engine_version,
            engine_exe,
            app_exe,
        })
    }

    #[test]
    fn an_upgrade_is_a_replaced_file_or_another_engine_version_and_the_app_wins() {
        let current = Some("/usr/bin/ck-desktop");
        let replaced = Some("/usr/bin/ck-desktop (deleted)");

        // Nothing changed, with or without an engine, or with no link read.
        assert_eq!(observed(Some(OWN), current, current), None);
        assert_eq!(observed(None, None, current), None);
        assert_eq!(observed(Some(OWN), None, None), None);

        // The engine is older (or newer) code, or its file was replaced.
        assert_eq!(
            observed(Some("0.9.0"), current, current),
            Some(Upgrade::Engine)
        );
        assert_eq!(
            observed(Some(OWN), replaced, current),
            Some(Upgrade::Engine)
        );
        // A supervisor an older deb's `/usr/bin/ck` started counts the same.
        assert_eq!(
            observed(Some(OWN), Some("/usr/bin/ck (deleted)"), None),
            Some(Upgrade::Engine)
        );

        // This window's own file was replaced: Reopen, whatever the engine.
        assert_eq!(observed(None, None, replaced), Some(Upgrade::App));
        assert_eq!(
            observed(Some("0.9.0"), replaced, replaced),
            Some(Upgrade::App)
        );

        // Only the exact suffix marks a replaced file.
        assert_eq!(
            observed(Some(OWN), Some("/opt/ck (deleted)/ck-desktop"), current),
            None
        );
        assert_eq!(
            observed(Some(OWN), Some("/usr/bin/ck-desktop(deleted)"), current),
            None
        );
    }

    // The link text is a Linux `/proc` path; on Windows it is not absolute.
    #[cfg(unix)]
    #[test]
    fn a_replaced_program_is_its_link_without_the_suffix_and_absolute() {
        assert_eq!(
            replaced_program("/usr/bin/ck-desktop (deleted)"),
            Some(PathBuf::from("/usr/bin/ck-desktop"))
        );
        // Not replaced, relative, or empty: nothing to start.
        assert_eq!(replaced_program("/usr/bin/ck-desktop"), None);
        assert_eq!(replaced_program("ck-desktop (deleted)"), None);
        assert_eq!(replaced_program(" (deleted)"), None);
    }
}
