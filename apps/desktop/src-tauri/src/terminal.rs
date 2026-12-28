//! Open terminal: the user's terminal in a site's folder, running
//! `ck site shell <slug>` so `php` and `composer` are the site's (D44).
//!
//! - **Which terminal:** the stored choice (`terminal` in
//!   `ck_core::settings`), else the system order of [`TERMINALS`]:
//!   `xdg-terminal-exec` (the user's `xdg-terminals.list`), Debian's
//!   `x-terminal-emulator`, then GNOME Terminal, Ptyxis, Konsole and Xfce
//!   Terminal. A choice that is not installed falls back to that order.
//! - **What it runs:** the packaged `ck` beside this program (`/usr/bin/ck`
//!   in the deb). Without it, the terminal opens a plain shell in the folder.
//! - **How:** found only in absolute `PATH` folders, spawned by that path
//!   with an argument list, never a shell string. Nothing on the system
//!   changes; the shims folder goes first on PATH inside `ck site shell`
//!   only, never on the spawned terminal (GNOME Terminal and Ptyxis hand the
//!   command to an instance that may already run, with its own environment).
//!
//! Linux only this round (D26): elsewhere Open terminal is refused and the
//! choice lists only the system default.

#[cfg(any(target_os = "linux", test))]
use std::ffi::OsString;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

use ck_core::settings::{self, TERMINAL_SYSTEM};
use ck_core::{Error, ErrorBody};
use serde::Serialize;

use crate::{body, current_paths};

/// Every terminal the app knows, in the system order, with the name the
/// Settings page shows.
const TERMINALS: [(&str, &str); 6] = [
    ("xdg-terminal-exec", "xdg-terminal-exec"),
    ("x-terminal-emulator", "x-terminal-emulator"),
    ("gnome-terminal", "GNOME Terminal"),
    ("ptyxis", "Ptyxis"),
    ("konsole", "Konsole"),
    ("xfce4-terminal", "Xfce Terminal"),
];

/// One entry of the Settings page's Terminal list.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct TerminalChoice {
    id: &'static str,
    label: &'static str,
}

/// The Settings page's Terminal list: `system` and the terminals found on
/// this computer. `selected` is the stored id while that terminal is
/// installed, otherwise `system` (what Open terminal then uses).
#[derive(Debug, Serialize)]
pub struct TerminalChoices {
    selected: String,
    choices: Vec<TerminalChoice>,
}

/// The terminal list and the current choice.
#[tauri::command]
pub fn terminal_choices() -> Result<TerminalChoices, ErrorBody> {
    let paths = current_paths()?;
    let stored = settings::load(&paths).map_err(|error| body(&error))?;
    Ok(choices(&stored.terminal, installed))
}

/// Stores the terminal choice (`system` or a known id) and returns the
/// list as [`terminal_choices`] does. An unknown id is refused.
#[tauri::command]
pub fn set_terminal(id: String) -> Result<TerminalChoices, ErrorBody> {
    if id != TERMINAL_SYSTEM && !TERMINALS.iter().any(|(known, _)| *known == id) {
        return Err(body(&Error::Internal(format!(
            "{id} is not a terminal CK Dev knows"
        ))));
    }
    let paths = current_paths()?;
    let mut stored = settings::load(&paths).map_err(|error| body(&error))?;
    stored.terminal = id;
    settings::save(&paths, &stored).map_err(|error| body(&error))?;
    Ok(choices(&stored.terminal, installed))
}

/// The list for `stored`, with `exists` saying whether a terminal is
/// installed.
fn choices(stored: &str, exists: impl Fn(&str) -> bool) -> TerminalChoices {
    let mut choices = vec![TerminalChoice {
        id: TERMINAL_SYSTEM,
        label: "System default",
    }];
    choices.extend(
        TERMINALS
            .iter()
            .filter(|(id, _)| exists(id))
            .map(|&(id, label)| TerminalChoice { id, label }),
    );
    let selected = if choices.iter().any(|choice| choice.id == stored) {
        stored.to_owned()
    } else {
        TERMINAL_SYSTEM.to_owned()
    };
    TerminalChoices { selected, choices }
}

/// The terminals to try, in order: the stored choice when it is
/// installed, then every installed one of the system order.
#[cfg(any(target_os = "linux", test))]
fn candidates(stored: &str, exists: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let mut order: Vec<&'static str> = TERMINALS
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| exists(id))
        .collect();
    if let Some(at) = order.iter().position(|id| *id == stored) {
        let chosen = order.remove(at);
        order.insert(0, chosen);
    }
    order
}

/// The command the terminal runs: `ck site shell <slug>` with the packaged
/// `ck`, or nothing (a plain shell in the folder) when it is missing.
#[cfg(any(target_os = "linux", test))]
fn shell_command(ck: Option<&Path>, slug: &str) -> Vec<OsString> {
    match ck {
        Some(ck) => vec![
            ck.as_os_str().to_owned(),
            "site".into(),
            "shell".into(),
            slug.into(),
        ],
        None => Vec::new(),
    }
}

/// The terminal whose argument form a Debian `x-terminal-emulator`
/// takes: the known terminal its link resolves to (`resolved` is that
/// file's name), else the policy's own `-e` form.
#[cfg(any(target_os = "linux", test))]
fn alternative_form(resolved: &str) -> &'static str {
    TERMINALS
        .iter()
        .map(|(id, _)| *id)
        // Linked to `xdg-terminal-exec`, the alternative keeps the policy's
        // `-e` form.
        .find(|id| *id == resolved && *id != "xdg-terminal-exec")
        .unwrap_or("x-terminal-emulator")
}

/// The arguments that open terminal `id` in `dir` running `command` (a
/// plain shell when it is empty). The caller also sets `dir` as every
/// terminal's working folder.
#[cfg(any(target_os = "linux", test))]
fn terminal_args(id: &str, dir: &Path, command: &[OsString]) -> Vec<OsString> {
    let joined = |flag: &str| {
        let mut arg = OsString::from(flag);
        arg.push(dir.as_os_str());
        arg
    };
    let (mut args, run) = match id {
        // No folder flag: an older one does not know `--dir=` and exits
        // without opening a terminal, which the fallback cannot see.
        "xdg-terminal-exec" => (Vec::new(), "--"),
        "gnome-terminal" => (vec![joined("--working-directory=")], "--"),
        "ptyxis" => (vec![joined("--working-directory=")], "--"),
        "konsole" => (vec!["--workdir".into(), dir.as_os_str().to_owned()], "-e"),
        "xfce4-terminal" => (vec![joined("--working-directory=")], "-x"),
        // Debian policy: `-e` and the command's words; no folder flag.
        _ => (Vec::new(), "-e"),
    };
    if !command.is_empty() {
        args.push(run.into());
        args.extend(command.iter().cloned());
    }
    args
}

/// Whether terminal `id` is in an absolute `PATH` folder.
#[cfg(target_os = "linux")]
fn installed(id: &str) -> bool {
    find_program(id, std::env::var_os("PATH").as_deref()).is_some()
}

/// No terminal is offered outside Linux this round.
#[cfg(not(target_os = "linux"))]
fn installed(_id: &str) -> bool {
    false
}

/// Opens the chosen terminal in the site's folder running
/// `ck site shell <slug>`. The child drops the `GDK_BACKEND=x11` this app
/// pins for itself (D26), so the terminal starts on the session's own
/// backend, and is reaped on a thread of its own.
#[cfg(target_os = "linux")]
#[tauri::command]
pub fn site_open_terminal(slug: String) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    let folder = crate::site_folder(&paths, &slug)?;
    let stored = settings::load(&paths).map_err(|error| body(&error))?;
    let command = shell_command(packaged_ck().as_deref(), &slug);
    let search = std::env::var_os("PATH");
    let exists = |id: &str| find_program(id, search.as_deref()).is_some();
    for id in candidates(&stored.terminal, exists) {
        let Some(exe) = find_program(id, search.as_deref()) else {
            continue;
        };
        let form = if id == "x-terminal-emulator" {
            std::fs::canonicalize(&exe)
                .ok()
                .and_then(|real| real.file_name()?.to_str().map(alternative_form))
                .unwrap_or(id)
        } else {
            id
        };
        let spawned = std::process::Command::new(&exe)
            .args(terminal_args(form, &folder, &command))
            .current_dir(&folder)
            .env_remove("GDK_BACKEND")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(body(&Error::os("start a terminal", error))),
        }
    }
    Err(body(&Error::Internal(
        "no terminal was found; install gnome-terminal, ptyxis, konsole or xfce4-terminal"
            .to_owned(),
    )))
}

/// Opening a terminal in a site's folder is Linux only this round.
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn site_open_terminal(slug: String) -> Result<(), ErrorBody> {
    let _ = slug;
    Err(crate::linux_only_this_round("Open terminal"))
}

/// The `ck` installed beside this program (both are in `/usr/bin` in the
/// deb), when it is an executable file.
#[cfg(target_os = "linux")]
fn packaged_ck() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let ck = std::env::current_exe().ok()?.parent()?.join("ck");
    std::fs::metadata(&ck)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .then_some(ck)
}

/// The first absolute folder in `search` (a `PATH` value) that holds
/// `program` as an executable file. Relative and empty entries, which name
/// the current folder, are skipped.
#[cfg(target_os = "linux")]
fn find_program(program: &str, search: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    std::env::split_paths(search?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    /// Each terminal gets its own folder flag (if any) and command separator, a
    /// plain shell gets no dangling separator, and the command's words
    /// pass through untouched. A Debian alternative takes the form of the
    /// known terminal it resolves to, else the policy's `-e`.
    #[test]
    fn each_terminal_gets_its_own_arguments() {
        let dir = Path::new("/home/u/My Site");
        let command = shell_command(Some(Path::new("/usr/bin/ck")), "my-site");
        assert_eq!(words(&command), ["/usr/bin/ck", "site", "shell", "my-site"]);
        assert!(shell_command(None, "my-site").is_empty());

        let cases: [(&str, &[&str]); 6] = [
            ("xdg-terminal-exec", &["--"]),
            ("x-terminal-emulator", &["-e"]),
            (
                "gnome-terminal",
                &["--working-directory=/home/u/My Site", "--"],
            ),
            ("ptyxis", &["--working-directory=/home/u/My Site", "--"]),
            ("konsole", &["--workdir", "/home/u/My Site", "-e"]),
            (
                "xfce4-terminal",
                &["--working-directory=/home/u/My Site", "-x"],
            ),
        ];
        for (id, head) in cases {
            let args = terminal_args(id, dir, &command);
            let mut expected = head.to_vec();
            expected.extend(["/usr/bin/ck", "site", "shell", "my-site"]);
            assert_eq!(words(&args), expected, "{id}");
            // Without a command: the folder flags only.
            let plain = terminal_args(id, dir, &[]);
            assert_eq!(words(&plain), head[..head.len() - 1], "{id} plain");
        }

        assert_eq!(alternative_form("ptyxis"), "ptyxis");
        assert_eq!(alternative_form("gnome-terminal"), "gnome-terminal");
        assert_eq!(
            alternative_form("gnome-terminal.wrapper"),
            "x-terminal-emulator"
        );
        assert_eq!(alternative_form("xdg-terminal-exec"), "x-terminal-emulator");
    }

    /// The installed choice is tried first; a choice that is missing,
    /// unknown or `system` leaves the system order of what is installed.
    /// The list offers `system` and the installed terminals only, and
    /// reads a missing choice as `system`.
    #[test]
    fn a_missing_choice_falls_back_to_the_system_order() {
        let here = |id: &str| matches!(id, "x-terminal-emulator" | "gnome-terminal" | "ptyxis");
        assert_eq!(
            candidates("ptyxis", here),
            ["ptyxis", "x-terminal-emulator", "gnome-terminal"]
        );
        for stored in ["konsole", TERMINAL_SYSTEM, "no-such-terminal"] {
            assert_eq!(
                candidates(stored, here),
                ["x-terminal-emulator", "gnome-terminal", "ptyxis"],
                "{stored}"
            );
        }
        assert!(candidates("ptyxis", |_| false).is_empty());

        let list = choices("ptyxis", here);
        assert_eq!(list.selected, "ptyxis");
        assert_eq!(
            list.choices.iter().map(|c| c.id).collect::<Vec<_>>(),
            [
                TERMINAL_SYSTEM,
                "x-terminal-emulator",
                "gnome-terminal",
                "ptyxis"
            ]
        );
        assert_eq!(choices("konsole", here).selected, TERMINAL_SYSTEM);
    }

    /// Open terminal looks only in absolute `PATH` folders, for an
    /// executable file, so a planted program in the site's folder (a
    /// relative or empty entry) is never the one found.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_is_found_only_in_absolute_path_folders() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("ck-desktop-find-{}", std::process::id()));
        let bin = root.join("bin");
        let other = root.join("other");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let tool = bin.join("konsole");
        std::fs::write(&tool, b"").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = other.join("konsole");
        std::fs::write(&plain, b"").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();

        // A relative entry that does lead to an executable `konsole`.
        let planted = root.join("planted");
        std::fs::create_dir_all(&planted).unwrap();
        let fake = planted.join("konsole");
        std::fs::write(&fake, b"").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let up = PathBuf::from("../".repeat(cwd.components().count()));
        let relative = up.join(planted.strip_prefix("/").unwrap());
        assert!(relative.is_relative() && relative.join("konsole").is_file());

        let search = std::env::join_paths([
            Path::new(""),
            relative.as_path(),
            other.as_path(),
            bin.as_path(),
        ])
        .unwrap();
        assert_eq!(find_program("konsole", Some(&search)), Some(tool));
        assert_eq!(find_program("konsole", None), None);
        let only_relative = std::env::join_paths([relative.as_path()]).unwrap();
        assert_eq!(find_program("konsole", Some(&only_relative)), None);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
