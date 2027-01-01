//! Whether the installed app changed under a running window or engine (a deb upgrade), detected on
//! the client. macOS and Windows compare versions only.

use std::path::PathBuf;

use serde::Serialize;

/// Added by the kernel once the executable was replaced or removed.
const REPLACED_SUFFIX: &str = " (deleted)";

/// What changed, for the window's banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Upgrade {
    Engine,
    App,
}

/// What [`decide`] looks at, each read by [`detect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed<'a> {
    pub own_version: &'a str,
    /// `None` with no engine.
    pub engine_version: Option<&'a str>,
    /// `None` when unread.
    pub engine_exe: Option<&'a str>,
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

/// Reads the executable links and decides for `own_version` and the running engine.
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

/// The replaced program's path, which now holds the new file; `None` unless the link has the suffix
/// and an absolute rest.
pub fn replaced_program(link: &str) -> Option<PathBuf> {
    let path = PathBuf::from(link.strip_suffix(REPLACED_SUFFIX)?);
    path.is_absolute().then_some(path)
}

fn is_replaced(link: &str) -> bool {
    link.ends_with(REPLACED_SUFFIX)
}

/// Only compared, so a reused pid at worst shows a needless banner.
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

/// No `/proc`: versions decide.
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

        assert_eq!(observed(Some(OWN), current, current), None);
        assert_eq!(observed(None, None, current), None);
        assert_eq!(observed(Some(OWN), None, None), None);

        assert_eq!(
            observed(Some("0.9.0"), current, current),
            Some(Upgrade::Engine)
        );
        assert_eq!(
            observed(Some(OWN), replaced, current),
            Some(Upgrade::Engine)
        );
        // An older deb's `/usr/bin/ck` supervisor counts too.
        assert_eq!(
            observed(Some(OWN), Some("/usr/bin/ck (deleted)"), None),
            Some(Upgrade::Engine)
        );

        assert_eq!(observed(None, None, replaced), Some(Upgrade::App));
        assert_eq!(
            observed(Some("0.9.0"), replaced, replaced),
            Some(Upgrade::App)
        );

        assert_eq!(
            observed(Some(OWN), Some("/opt/ck (deleted)/ck-desktop"), current),
            None
        );
        assert_eq!(
            observed(Some(OWN), Some("/usr/bin/ck-desktop(deleted)"), current),
            None
        );
    }

    // A Linux `/proc` path is not absolute on Windows.
    #[cfg(unix)]
    #[test]
    fn a_replaced_program_is_its_link_without_the_suffix_and_absolute() {
        assert_eq!(
            replaced_program("/usr/bin/ck-desktop (deleted)"),
            Some(PathBuf::from("/usr/bin/ck-desktop"))
        );
        assert_eq!(replaced_program("/usr/bin/ck-desktop"), None);
        assert_eq!(replaced_program("ck-desktop (deleted)"), None);
        assert_eq!(replaced_program(" (deleted)"), None);
    }
}
