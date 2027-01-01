//! Open terminal in a site's folder, with the terminal commands first on PATH (D47).
//!
//! The terminal is the stored choice, else [`TERMINALS`] order. It runs `/bin/sh <enter script>
//! <folder>`, found only in absolute `PATH` folders and never through a shell string. PATH
//! changes only inside that shell, since GNOME Terminal and Ptyxis may reuse a running instance.
//! Linux only so far (D26).

#[cfg(any(target_os = "linux", test))]
use std::ffi::OsString;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use ck_core::launchers;
use ck_core::settings::{self, TERMINAL_SYSTEM};
use ck_core::{Error, ErrorBody};
use serde::Serialize;

use crate::{body, current_paths};

/// In the system order, with the names Settings shows.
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

/// `selected` is the stored id while installed, else `system`.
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

/// Unknown ids are refused.
#[tauri::command]
pub fn set_terminal(id: String) -> Result<TerminalChoices, ErrorBody> {
    if id != TERMINAL_SYSTEM && !TERMINALS.iter().any(|(known, _)| *known == id) {
        return Err(body(&Error::Internal(format!(
            "{id} is not a terminal CK Dev knows"
        ))));
    }
    let paths = current_paths()?;
    let stored =
        settings::update(&paths, |stored| stored.terminal = id).map_err(|error| body(&error))?;
    Ok(choices(&stored.terminal, installed))
}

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

/// The installed stored choice first, then the system order.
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

/// A fixed path, never a `PATH` lookup.
#[cfg(any(target_os = "linux", test))]
const SH: &str = "/bin/sh";

/// Absolute `sh`, so the script needs no executable bit.
#[cfg(any(target_os = "linux", test))]
fn shell_command(enter: &Path, folder: &Path) -> Vec<OsString> {
    vec![
        SH.into(),
        enter.as_os_str().to_owned(),
        folder.as_os_str().to_owned(),
    ]
}

/// The terminal `x-terminal-emulator` resolves to, else the Debian `-e` form.
#[cfg(any(target_os = "linux", test))]
fn alternative_form(resolved: &str) -> &'static str {
    TERMINALS
        .iter()
        .map(|(id, _)| *id)
        // If it links to `xdg-terminal-exec`, keep `-e`.
        .find(|id| *id == resolved && *id != "xdg-terminal-exec")
        .unwrap_or("x-terminal-emulator")
}

/// The caller also sets `dir` as the working folder.
#[cfg(any(target_os = "linux", test))]
fn terminal_args(id: &str, dir: &Path, command: &[OsString]) -> Vec<OsString> {
    let joined = |flag: &str| {
        let mut arg = OsString::from(flag);
        arg.push(dir.as_os_str());
        arg
    };
    let (mut args, run) = match id {
        // No `--dir=`: older ones exit silently.
        "xdg-terminal-exec" => (Vec::new(), "--"),
        "gnome-terminal" => (vec![joined("--working-directory=")], "--"),
        "ptyxis" => (vec![joined("--working-directory=")], "--"),
        "konsole" => (vec!["--workdir".into(), dir.as_os_str().to_owned()], "-e"),
        "xfce4-terminal" => (vec![joined("--working-directory=")], "-x"),
        // Debian policy `-e`.
        _ => (Vec::new(), "-e"),
    };
    args.push(run.into());
    args.extend(command.iter().cloned());
    args
}

#[cfg(target_os = "linux")]
fn installed(id: &str) -> bool {
    find_program(id, std::env::var_os("PATH").as_deref()).is_some()
}

/// None outside Linux yet (D26).
#[cfg(not(target_os = "linux"))]
fn installed(_id: &str) -> bool {
    false
}

/// Rewrites the script first. Drops our `GDK_BACKEND=x11` (D26) and reaps the child.
#[cfg(target_os = "linux")]
#[tauri::command]
pub fn site_open_terminal(slug: String) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    let folder = crate::site_folder(&paths, &slug)?;
    let stored = settings::load(&paths).map_err(|error| body(&error))?;
    let enter = launchers::enter_script(&paths).map_err(|error| body(&error))?;
    let command = shell_command(&enter, &folder);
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

/// Linux only so far (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn site_open_terminal(slug: String) -> Result<(), ErrorBody> {
    let _ = slug;
    Err(crate::linux_only_this_round("Open terminal"))
}

/// Skips relative and empty `PATH` entries, which mean the current folder.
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

    #[test]
    fn each_terminal_gets_its_own_arguments() {
        let dir = Path::new("/home/u/My Site");
        let enter = Path::new("/home/u/.local/share/ck-dev/launchers/enter");
        let command = shell_command(enter, dir);
        let run = [
            "/bin/sh",
            "/home/u/.local/share/ck-dev/launchers/enter",
            "/home/u/My Site",
        ];
        assert_eq!(words(&command), run);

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
            expected.extend(run);
            assert_eq!(words(&args), expected, "{id}");
        }

        assert_eq!(alternative_form("ptyxis"), "ptyxis");
        assert_eq!(alternative_form("gnome-terminal"), "gnome-terminal");
        assert_eq!(
            alternative_form("gnome-terminal.wrapper"),
            "x-terminal-emulator"
        );
        assert_eq!(alternative_form("xdg-terminal-exec"), "x-terminal-emulator");
    }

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

    /// A planted program in the site's folder (relative or empty entry) is never found.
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
