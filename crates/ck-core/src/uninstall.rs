//! Taking CK Dev off a computer (Linux only so far, D26).
//!
//! - **User level** ([`user_cleanup`], "Remove CK Dev from this computer"
//!   and `ck uninstall --all`): stops the engine, takes the CA out of the
//!   user's own stores, removes the autostart entry and the terminal
//!   commands (our stubs in `~/.local/bin` and the scripts in the data
//!   folder) and, with `purge`,
//!   deletes the data folder `Paths` names (only a real, private folder,
//!   never a link, and only after the engine stopped; site folders are never
//!   touched). No prompt.
//! - **Root level** ([`root_cleanup`], the package's `prerm` on remove,
//!   through `ck-desktop pkg-prerm`): stops every user's packaged
//!   supervisor with SIGTERM (never SIGKILL) and one bounded wait, takes
//!   the marked block out of `/etc/hosts` and removes the system CA. Each
//!   step runs even when an earlier one failed, and it never fails the
//!   removal.
//!
//! macOS and Windows answer "not supported on this OS yet" (D26).

use std::time::Duration;

use crate::client::SUPERVISOR_RUN_ARGS;
use crate::error::Result;
use crate::paths::Paths;

/// The executables the deb installs.
pub const PACKAGED_PROGRAMS: [&str; 1] = ["/usr/bin/ck-desktop"];

/// Executables older debs installed. A supervisor one of them still runs
/// (started before an upgrade) is recognised and stopped at package
/// removal like a current one.
pub const LEGACY_PROGRAMS: [&str; 1] = ["/usr/bin/ck"];

/// Whether this OS has the cleanup (D26).
pub const SUPPORTED: bool = cfg!(target_os = "linux");

/// The step that finishes the removal after the user-level cleanup.
pub const REMOVE_PACKAGE_COMMAND: &str = "sudo apt remove ck-dev";

/// The one wait, in total, for every signalled supervisor to stop its
/// services and exit; they stop at the same time, so one shutdown's
/// budget covers them all. A supervisor still running after it is left
/// running.
pub const SUPERVISOR_STOP_WAIT: Duration = crate::service::adapters::SHUTDOWN_BUDGET;

/// The suffix the kernel adds to `/proc/<pid>/exe` when the file the
/// process started from was replaced or removed (an upgrade).
const DELETED_SUFFIX: &str = " (deleted)";

/// What the user-level cleanup did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserCleanup {
    /// An engine was running and stopped.
    pub engine_stopped: bool,
    pub autostart_removed: bool,
    /// A terminal command stub of ours, or the data folder's launcher
    /// scripts, was removed.
    pub launchers_removed: bool,
    pub data_removed: bool,
    /// Each step that could not finish ("<store>: <reason>"); the others
    /// still ran.
    pub problems: Vec<String>,
}

/// What the root cleanup did; it never fails as a whole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootCleanup {
    pub supervisors_stopped: usize,
    pub hosts_block_removed: bool,
    pub ca_removed: bool,
    pub problems: Vec<String>,
}

/// The user-level cleanup for the profile `paths` names.
pub async fn user_cleanup(paths: &Paths, purge: bool) -> Result<UserCleanup> {
    #[cfg(target_os = "linux")]
    {
        Ok(imp::user_cleanup(paths, purge, crate::trust::remove_user_stores).await)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (paths, purge);
        Err(crate::error::Error::Internal(LINUX_ONLY.to_owned()))
    }
}

#[cfg(not(target_os = "linux"))]
const LINUX_ONLY: &str = "removing CK Dev from this computer is not supported on this OS yet (D26)";

/// Whether a process is a packaged supervisor: `exe_link` is the kernel's
/// executable link text (one of [`PACKAGED_PROGRAMS`] or
/// [`LEGACY_PROGRAMS`], with or without
/// ` (deleted)`) and `args` the arguments after the program, exactly
/// `supervisor run` with or without `--detached`.
pub fn is_packaged_supervisor(exe_link: &str, args: &[&str]) -> bool {
    // `supervisor run`, then `--detached` as `client::ensure` spawns it.
    let (run, _detached) = SUPERVISOR_RUN_ARGS.split_at(2);
    is_packaged_program(exe_link) && (args == run || args == SUPERVISOR_RUN_ARGS)
}

/// Whether `exe_link` names one of [`PACKAGED_PROGRAMS`] or
/// [`LEGACY_PROGRAMS`], with or without ` (deleted)`.
fn is_packaged_program(exe_link: &str) -> bool {
    let program = exe_link.strip_suffix(DELETED_SUFFIX).unwrap_or(exe_link);
    PACKAGED_PROGRAMS.contains(&program) || LEGACY_PROGRAMS.contains(&program)
}

/// The root-level cleanup. Takes no input; the caller has checked it runs
/// as root.
pub fn root_cleanup() -> RootCleanup {
    #[cfg(target_os = "linux")]
    {
        imp::root_cleanup()
    }
    #[cfg(not(target_os = "linux"))]
    {
        RootCleanup {
            problems: vec![LINUX_ONLY.to_owned()],
            ..RootCleanup::default()
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use ck_sys::unix::{self, Delivery, Pid, Signal};

    use super::{
        RootCleanup, SUPERVISOR_STOP_WAIT, UserCleanup, is_packaged_program, is_packaged_supervisor,
    };
    use crate::error::{Error, Result};
    use crate::paths::Paths;
    use crate::service::identity::{self, IdentityCheck};
    use crate::service::record;
    use crate::{autostart, client, hosts, launchers, layout, site, trust};

    /// How often the wait looks again.
    const POLL: Duration = Duration::from_millis(250);

    pub(super) async fn user_cleanup(
        paths: &Paths,
        purge: bool,
        remove_stores: impl FnOnce(&Paths) -> trust::UserStores,
    ) -> UserCleanup {
        let mut done = UserCleanup::default();
        let engine = client::shutdown(paths).await;
        match &engine {
            Ok(was_running) => done.engine_stopped = *was_running,
            Err(error) => done.problems.push(format!("engine: {error}")),
        }
        // Before the purge: the stores' scratch copies live in the data
        // folder.
        for failure in remove_stores(paths).failed {
            done.problems
                .push(format!("{}: {}", failure.store, failure.reason));
        }
        match autostart::disable(paths) {
            Ok(removed) => done.autostart_removed = removed,
            Err(error) => done.problems.push(format!("start at login: {error}")),
        }
        match launchers::remove_all(paths) {
            Ok(removed) => done.launchers_removed = removed,
            Err(error) => done.problems.push(format!("terminal commands: {error}")),
        }
        if purge {
            if engine.is_err() {
                // MySQL may still have its files open.
                done.problems
                    .push("data folder: kept, because the engine did not stop".to_owned());
            } else {
                match purge_data(paths) {
                    Ok(removed) => done.data_removed = removed,
                    Err(error) => done.problems.push(format!("data folder: kept: {error}")),
                }
            }
        }
        done
    }

    /// Deletes the data folder when it is the real, private folder `paths`
    /// names (never a link, never through one), holds CK Dev's `run/` and
    /// `state/` folders, no recorded service is still alive and no site's
    /// folder lies inside it. `Ok(false)` when there is no data folder.
    fn purge_data(paths: &Paths) -> Result<bool> {
        let data = &paths.data;
        match fs::symlink_metadata(data) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(Error::io("inspect", data, e)),
        }
        layout::check_private_dir(data)?;
        for dir in [paths.run_dir(), paths.state_dir()] {
            if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
                return Err(Error::Internal(format!(
                    "{} does not look like a CK Dev data folder (no {})",
                    data.display(),
                    dir.display()
                )));
            }
        }
        if let Some(service) = live_service(paths)? {
            return Err(Error::Internal(format!(
                "the service {service} is still running"
            )));
        }
        if let Some(root) = site_inside(paths)? {
            return Err(Error::Internal(format!(
                "the site folder {} is inside it, and site folders are never removed",
                root.display()
            )));
        }
        // `remove_dir_all` removes links inside the folder, never what
        // they point at.
        fs::remove_dir_all(data).map_err(|e| Error::io("remove", data, e))?;
        Ok(true)
    }

    /// A recorded service whose process may still run: its identity still
    /// matches, or cannot be checked (a failed inspection is not proof of
    /// exit). A record without an identity was never adoptable and blocks
    /// nothing.
    fn live_service(paths: &Paths) -> Result<Option<String>> {
        for scanned in record::scan(paths)? {
            let Some(found) = scanned.record else {
                continue;
            };
            let (Some(identity), Ok(pid)) = (&found.identity, Pid::new(found.pid)) else {
                continue;
            };
            if !matches!(identity::check(pid, identity), IdentityCheck::Gone(_)) {
                return Ok(Some(found.service.to_string()));
            }
        }
        Ok(None)
    }

    /// A site folder (the site directory or its running directory) inside
    /// the data folder, which adding a site refuses but a hand-edited list
    /// could hold. The list is parsed without the on-disk checks, so a site
    /// whose folder is gone does not block the purge; a list that cannot be
    /// read does. A site folder around the data folder is not checked: the
    /// purge removes only the data folder, so no file of such a site's own
    /// is touched.
    fn site_inside(paths: &Paths) -> Result<Option<PathBuf>> {
        let store = site::store_path(paths);
        let bytes = match fs::read(&store) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("read", &store, e)),
        };
        let data =
            fs::canonicalize(&paths.data).map_err(|e| Error::io("resolve", &paths.data, e))?;
        for entry in site::parse(&bytes, &store)? {
            for folder in [entry.root.clone(), entry.web_root()] {
                let resolved = fs::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
                if folder.starts_with(&paths.data) || resolved.starts_with(&data) {
                    return Ok(Some(folder));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn root_cleanup() -> RootCleanup {
        let mut done = RootCleanup::default();

        let (stopped, problems) = stop_supervisors(SUPERVISOR_STOP_WAIT);
        done.supervisors_stopped = stopped;
        done.problems.extend(problems);

        match hosts::remove_from(Path::new(hosts::HOSTS_FILE)) {
            Ok(removed) => done.hosts_block_removed = removed,
            Err(error) => done
                .problems
                .push(format!("hosts file: {error}; it is left as it is")),
        }

        let present = fs::symlink_metadata(trust::installed_path()).is_ok();
        match trust::remove() {
            Ok(()) => done.ca_removed = present,
            Err(error) => done.problems.push(format!("system CA: {error}")),
        }
        done
    }

    /// Sends SIGTERM to every packaged supervisor of every user, then waits
    /// at most `wait` in total for them to exit. Never SIGKILL: each one
    /// stops its services itself, and MySQL is protected (D20). Returns how
    /// many exited, and a line for each one that could not be signalled or
    /// is still running.
    fn stop_supervisors(wait: Duration) -> (usize, Vec<String>) {
        let mut problems = Vec::new();
        let entries = match fs::read_dir("/proc") {
            Ok(entries) => entries,
            Err(error) => {
                problems.push(format!(
                    "cannot list /proc ({error}); no supervisor was stopped"
                ));
                return (0, problems);
            }
        };
        let own = std::process::id();
        let mut pending = Vec::new();
        for entry in entries.flatten() {
            let Some(raw) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(pid) = Pid::new(raw) else {
                continue;
            };
            if raw == own {
                continue;
            }
            match signal_if_supervisor(pid) {
                Ok(Some(start_time)) => pending.push((pid, start_time)),
                Ok(None) => {}
                Err(reason) => problems.push(format!("supervisor {pid}: {reason}")),
            }
        }

        let signalled = pending.len();
        let deadline = Instant::now() + wait;
        loop {
            pending.retain(|(pid, start_time)| still_running(*pid, *start_time));
            if pending.is_empty() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(POLL);
        }
        for (pid, _) in &pending {
            problems.push(format!(
                "supervisor {pid} did not stop within {} s; it is left running (never killed)",
                wait.as_secs()
            ));
        }
        (signalled - pending.len(), problems)
    }

    /// Signals `pid` with SIGTERM when it is a packaged supervisor, and
    /// returns its start time. The start time is read before and after the
    /// executable link and the arguments, so both belong to the process
    /// that is signalled. The executable link is matched first, so another
    /// program's arguments are never read, and only a process in this
    /// mount namespace counts: in another one (a container) the same path
    /// names another file. The owner is not compared: as root every
    /// supervisor belongs to another user.
    fn signal_if_supervisor(pid: Pid) -> std::result::Result<Option<u64>, String> {
        let Ok(Some(first)) = identity::read(pid) else {
            return Ok(None);
        };
        let dir = Path::new("/proc").join(pid.to_string());
        let Ok(exe) = fs::read_link(dir.join("exe")) else {
            return Ok(None);
        };
        let Some(exe) = exe.to_str() else {
            return Ok(None);
        };
        if !is_packaged_program(exe) {
            return Ok(None);
        }
        if !same_mount_namespace(&dir.join(MOUNT_NS), &Path::new("/proc/self").join(MOUNT_NS)) {
            return Ok(None);
        }
        let Ok(cmdline) = fs::read(dir.join("cmdline")) else {
            return Ok(None);
        };
        let Some(args) = program_args(&cmdline) else {
            return Ok(None);
        };
        if !is_packaged_supervisor(exe, &args) {
            return Ok(None);
        }
        match identity::read(pid) {
            Ok(Some(again)) if again.start_time == first.start_time => {}
            // It exited, or the pid now names another process.
            _ => return Ok(None),
        }
        match unix::signal_process(pid, Signal::Term) {
            Ok(Delivery::Sent) => Ok(Some(first.start_time)),
            Ok(Delivery::NoSuchProcess) => Ok(None),
            Err(error) => Err(format!("cannot send it SIGTERM: {error}")),
        }
    }

    /// A process's mount namespace link under `/proc/<pid>`.
    const MOUNT_NS: &str = "ns/mnt";

    /// Whether two `ns/mnt` links name the same namespace (`mnt:[<inode>]`).
    /// A link that cannot be read is not the same.
    fn same_mount_namespace(theirs: &Path, ours: &Path) -> bool {
        match (fs::read_link(theirs), fs::read_link(ours)) {
            (Ok(theirs), Ok(ours)) => theirs == ours,
            _ => false,
        }
    }

    /// Whether the process signalled at `start_time` still runs. A failed
    /// inspection is not proof of exit.
    fn still_running(pid: Pid, start_time: u64) -> bool {
        match identity::read(pid) {
            Ok(Some(now)) => now.start_time == start_time,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// The arguments after the program in `/proc/<pid>/cmdline`, where the
    /// kernel ends each argument with a NUL. `None` for an empty line (a
    /// kernel thread or a zombie) or text that is not UTF-8.
    fn program_args(cmdline: &[u8]) -> Option<Vec<&str>> {
        let text = std::str::from_utf8(cmdline).ok()?.strip_suffix('\0')?;
        let mut parts = text.split('\0');
        parts.next()?;
        Some(parts.collect())
    }

    #[cfg(test)]
    mod tests {
        use std::fs;
        use std::os::unix::fs::{PermissionsExt, symlink};

        use std::path::Path;

        use ck_sys::unix::Pid;

        use super::{program_args, same_mount_namespace, user_cleanup};
        use crate::paths::{Paths, Profile};
        use crate::service::identity;
        use crate::service::record::{self, RECORD_SCHEMA, ServiceRecord};
        use crate::service::spec::ServiceId;
        use crate::test_support::TempDir;
        use crate::trust::{StoreFailure, UserStores};
        use crate::{autostart, layout};

        /// An isolated profile: the autostart entry lands under the
        /// temporary home, never the user's own `~/.config`.
        fn profile(dir: &TempDir) -> Paths {
            let home = dir.path().join("home");
            fs::create_dir_all(&home).unwrap();
            Paths {
                data: home.join("ck-dev"),
                home,
                profile: Profile::Isolated,
            }
        }

        /// The store removal the cleanup is handed, in place of the real
        /// one that runs `certutil`: it records the call and reports one
        /// store it could not change.
        fn fake_stores(called: &std::cell::Cell<bool>) -> impl FnOnce(&Paths) -> UserStores + '_ {
            move |_: &Paths| {
                called.set(true);
                UserStores {
                    failed: vec![StoreFailure {
                        store: "firefox (default)".to_owned(),
                        reason: "certutil failed".to_owned(),
                    }],
                    ..UserStores::default()
                }
            }
        }

        fn with_entry_and_data(paths: &Paths) {
            layout::ensure(paths).unwrap();
            fs::write(paths.data.join("state").join("marker"), "x").unwrap();
            let entry = paths.autostart_file().unwrap();
            fs::create_dir_all(entry.parent().unwrap()).unwrap();
            fs::write(
                &entry,
                format!(
                    "[Desktop Entry]\nType=Application\nName=CK Dev\nExec=/usr/bin/ck-desktop --background\n{}=1\n",
                    autostart::MARKER_KEY
                ),
            )
            .unwrap();
        }

        #[tokio::test]
        async fn without_purge_the_entry_goes_and_the_data_stays() {
            let dir = TempDir::new("uninstall-keep");
            let paths = profile(&dir);
            with_entry_and_data(&paths);
            let launchers = paths.launchers_dir();
            fs::create_dir_all(launchers.join("bin")).unwrap();
            fs::write(launchers.join("bin").join("php"), "#!/bin/sh\n").unwrap();
            let called = std::cell::Cell::new(false);

            let done = user_cleanup(&paths, false, fake_stores(&called)).await;

            assert!(called.get(), "the user stores were cleared");
            assert!(!done.engine_stopped, "no engine ran in this profile");
            assert!(done.autostart_removed);
            assert!(!paths.autostart_file().unwrap().exists());
            assert!(done.launchers_removed);
            assert!(!launchers.exists());
            assert!(!done.data_removed);
            assert!(paths.data.join("state").join("marker").exists());
            assert_eq!(
                done.problems,
                vec!["firefox (default): certutil failed".to_owned()]
            );
        }

        #[tokio::test]
        async fn purge_removes_the_data_folder_but_no_site_folder() {
            let dir = TempDir::new("uninstall-purge");
            let paths = profile(&dir);
            with_entry_and_data(&paths);
            let site = paths.home.join("projects").join("myapp");
            fs::create_dir_all(&site).unwrap();
            fs::write(site.join("index.php"), "<?php").unwrap();
            // A link inside the data folder to the site: only the link goes.
            symlink(&site, paths.data.join("state").join("to-site")).unwrap();
            let called = std::cell::Cell::new(false);

            let done = user_cleanup(&paths, true, fake_stores(&called)).await;

            assert!(done.data_removed, "{:?}", done.problems);
            assert!(fs::symlink_metadata(&paths.data).is_err());
            assert!(
                site.join("index.php").exists(),
                "the site folder is untouched"
            );
            assert!(!paths.autostart_file().unwrap().exists());
        }

        /// A store with the running-directory and HTTPS fields parses, and a
        /// running directory that resolves into the data folder keeps it.
        #[tokio::test]
        async fn a_running_directory_inside_the_data_folder_blocks_the_purge() {
            let dir = TempDir::new("uninstall-web-dir");
            let paths = profile(&dir);
            with_entry_and_data(&paths);
            let site = paths.home.join("projects").join("myapp");
            fs::create_dir_all(&site).unwrap();
            let inner = paths.data.join("state").join("inner");
            fs::create_dir(&inner).unwrap();
            fs::write(inner.join("index.php"), "<?php").unwrap();
            symlink(&inner, site.join("public")).unwrap();
            let store = crate::site::Site {
                slug: "myapp".to_owned(),
                root: site.clone(),
                php_line: "8.5".to_owned(),
                rewrite: crate::site::Rewrite::CleanUrls,
                web_dir: "public".to_owned(),
                https: false,
                node: None,
                startup: None,
            };
            fs::write(
                crate::site::store_path(&paths),
                serde_json::to_vec(&[store]).unwrap(),
            )
            .unwrap();
            let called = std::cell::Cell::new(false);

            let done = user_cleanup(&paths, true, fake_stores(&called)).await;

            assert!(!done.data_removed);
            assert!(
                done.problems
                    .iter()
                    .any(|problem| problem.contains("is inside it")),
                "{:?}",
                done.problems
            );
            assert!(inner.join("index.php").exists());
        }

        #[tokio::test]
        async fn a_linked_data_folder_is_never_purged() {
            let dir = TempDir::new("uninstall-link");
            let paths = profile(&dir);
            let real = dir.path().join("elsewhere");
            fs::create_dir(&real).unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(real.join("keep"), "x").unwrap();
            symlink(&real, &paths.data).unwrap();
            let called = std::cell::Cell::new(false);

            let done = user_cleanup(&paths, true, fake_stores(&called)).await;

            assert!(!done.data_removed);
            assert!(
                done.problems
                    .iter()
                    .any(|problem| problem.starts_with("data folder: kept")),
                "{:?}",
                done.problems
            );
            assert!(
                fs::symlink_metadata(&paths.data)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(real.join("keep").exists(), "the link's target is untouched");
        }

        /// A recorded service whose process is still alive (here the test
        /// process itself) keeps the data folder.
        #[tokio::test]
        async fn a_live_recorded_service_blocks_the_purge() {
            let dir = TempDir::new("uninstall-live");
            let paths = profile(&dir);
            with_entry_and_data(&paths);
            let own = Pid::new(std::process::id()).unwrap();
            record::write(
                &paths,
                &ServiceRecord {
                    schema: RECORD_SCHEMA,
                    service: ServiceId::new("mysql").unwrap(),
                    port: 3306,
                    pid: own.get(),
                    identity: identity::read(own).unwrap(),
                },
            )
            .unwrap();
            let called = std::cell::Cell::new(false);

            let done = user_cleanup(&paths, true, fake_stores(&called)).await;

            assert!(!done.data_removed);
            assert!(
                done.problems
                    .iter()
                    .any(|problem| problem.contains("mysql is still running")),
                "{:?}",
                done.problems
            );
            assert!(paths.data.join("state").join("marker").exists());
        }

        /// Only the same `mnt:[<inode>]` text counts; a link that cannot be
        /// read never does.
        #[test]
        fn only_the_same_mount_namespace_counts() {
            let dir = TempDir::new("uninstall-ns");
            let link = |name: &str, target: &str| {
                let path = dir.path().join(name);
                symlink(target, &path).unwrap();
                path
            };
            let ours = link("ours", "mnt:[4026531841]");
            let same = link("same", "mnt:[4026531841]");
            let other = link("other", "mnt:[4026532999]");
            assert!(same_mount_namespace(&same, &ours));
            assert!(!same_mount_namespace(&other, &ours));
            assert!(!same_mount_namespace(&dir.path().join("gone"), &ours));
            assert!(same_mount_namespace(
                Path::new("/proc/self/ns/mnt"),
                Path::new("/proc/thread-self/ns/mnt")
            ));
        }

        #[test]
        fn program_args_are_the_arguments_after_the_program() {
            assert_eq!(
                program_args(b"/usr/bin/ck-desktop\0supervisor\0run\0--detached\0"),
                Some(vec!["supervisor", "run", "--detached"])
            );
            assert_eq!(program_args(b"ck\0"), Some(vec![]));
            assert_eq!(program_args(b""), None, "a kernel thread or a zombie");
            assert_eq!(
                program_args(b"ck\0supervisor run"),
                None,
                "a rewritten line without the final NUL"
            );
            assert_eq!(program_args(b"ck\0\xff\0"), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LEGACY_PROGRAMS, PACKAGED_PROGRAMS, is_packaged_supervisor};

    /// The deb holds the app alone; the old CLI's path only recognises a
    /// supervisor an older deb started.
    #[test]
    fn only_a_packaged_supervisor_matches() {
        assert_eq!(PACKAGED_PROGRAMS, ["/usr/bin/ck-desktop"]);
        assert_eq!(LEGACY_PROGRAMS, ["/usr/bin/ck"]);
        for exe in [
            "/usr/bin/ck-desktop",
            "/usr/bin/ck",
            "/usr/bin/ck-desktop (deleted)",
            "/usr/bin/ck (deleted)",
        ] {
            assert!(
                is_packaged_supervisor(exe, &["supervisor", "run", "--detached"]),
                "{exe}"
            );
            assert!(is_packaged_supervisor(exe, &["supervisor", "run"]), "{exe}");
        }
        for (exe, args) in [
            // Another program, or ours from another place.
            (
                "/usr/local/bin/ck",
                &["supervisor", "run", "--detached"][..],
            ),
            (
                "/home/me/ckm-dev/target/debug/ck",
                &["supervisor", "run"][..],
            ),
            ("/usr/bin/ck-desktop-old", &["supervisor", "run"][..]),
            (
                "/usr/bin/ck (deleted) (deleted)",
                &["supervisor", "run"][..],
            ),
            ("/usr/bin/ck(deleted)", &["supervisor", "run"][..]),
            (" /usr/bin/ck", &["supervisor", "run"][..]),
            // Our program, but not the supervisor.
            ("/usr/bin/ck-desktop", &[][..]),
            ("/usr/bin/ck-desktop", &["--background"][..]),
            ("/usr/bin/ck", &["supervisor", "stop"][..]),
            ("/usr/bin/ck", &["supervisor"][..]),
            ("/usr/bin/ck", &["supervisor", "run", "--detached", "x"][..]),
            ("/usr/bin/ck", &["supervisor", "run", "--detached=true"][..]),
            ("/usr/bin/ck", &["run", "supervisor"][..]),
            ("/usr/bin/ck", &["--detached", "supervisor", "run"][..]),
            ("/usr/bin/ck-desktop", &["pkg-prerm"][..]),
        ] {
            assert!(!is_packaged_supervisor(exe, args), "{exe} {args:?}");
        }
    }
}
