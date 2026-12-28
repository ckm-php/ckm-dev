//! The Settings and About pages' commands: the stored settings, start at
//! login, the port check, Open data folder and the third-party notices.
//! Theme, close to tray, "bring services back at login" and the terminal
//! (`crate::terminal`) are `ck_core::settings`; the `php` and `composer`
//! commands are `ck_core::shims`; start at login is the autostart entry itself
//! (`ck_core::autostart`).

use ck_core::portcheck::{self, Holder};
use ck_core::service::ServiceState;
use ck_core::settings::{self, Settings};
use ck_core::shims::{self, ShimState, ShimStatus};
use ck_core::{Error, ErrorBody, autostart, hosts, layout, ports};
use serde::Serialize;

use crate::{Engine, Shell, body, current_paths, open_folder, read_status, run_blocking};

/// The Settings page in one read.
#[derive(Debug, Serialize)]
pub struct SettingsInfo {
    settings: Settings,
    /// The autostart entry exists, is ours and is not turned off.
    start_at_login: bool,
    /// Start at login and the port check exist on this OS (Linux only
    /// this round, D26).
    start_at_login_supported: bool,
    /// The tray was created this run, so close to tray can apply.
    tray: bool,
}

/// One port the engine needs and who holds it.
#[derive(Debug, Serialize)]
pub struct PortInfo {
    /// `HTTP`, `HTTPS`, `MySQL`, `Valkey`, `Mailpit SMTP` or `Mailpit inbox`.
    label: &'static str,
    port: u16,
    /// `free`, `ck` (held by CK Dev), `other` or `unknown`.
    state: &'static str,
    /// The CK Dev service holding it, for `ck`.
    service: Option<String>,
    /// The other program or user, for `other`.
    holder: Option<String>,
}

#[tauri::command]
pub fn settings_get(shell: tauri::State<'_, Shell>) -> Result<SettingsInfo, ErrorBody> {
    let paths = current_paths()?;
    let stored = settings::load(&paths).map_err(|error| body(&error))?;
    let supported = cfg!(target_os = "linux");
    let start_at_login = if supported {
        autostart::is_enabled(&paths).map_err(|error| body(&error))?
    } else {
        false
    };
    Ok(SettingsInfo {
        settings: stored,
        start_at_login,
        start_at_login_supported: supported,
        tray: shell.tray(),
    })
}

/// Stores the page's settings and returns them as stored. The terminal
/// choice is `set_terminal`'s alone: the stored one is kept, so a page
/// that sends an older or missing `terminal` never resets it.
#[tauri::command]
pub fn settings_set(mut settings: Settings) -> Result<Settings, ErrorBody> {
    let paths = current_paths()?;
    settings.terminal = settings::load(&paths)
        .map(|stored| stored.terminal)
        .unwrap_or_else(|_| settings::TERMINAL_SYSTEM.to_owned());
    settings::save(&paths, &settings).map_err(|error| body(&error))?;
    Ok(settings)
}

/// Turns start at login on or off; returns the new state. The entry runs
/// this program's own file, which must not have been replaced under it.
#[tauri::command]
pub fn autostart_set(enabled: bool) -> Result<bool, ErrorBody> {
    let paths = current_paths()?;
    if enabled {
        let program = hosts::program_path().map_err(|error| body(&error))?;
        autostart::enable(&paths, &program).map_err(|error| body(&error))?;
    } else {
        autostart::disable(&paths).map_err(|error| body(&error))?;
    }
    autostart::is_enabled(&paths).map_err(|error| body(&error))
}

/// The ports the engine needs, with the service that serves each. The
/// labels key the window's rows, so each is distinct.
const CHECKED: [(&str, u16, &str); 6] = [
    ("HTTP", ports::WEB, "nginx"),
    ("HTTPS", ports::HTTPS, "nginx"),
    ("MySQL", ports::MYSQL, "mysql"),
    ("Valkey", ports::VALKEY, "valkey"),
    ("Mailpit SMTP", ports::MAIL_SMTP, "mailpit"),
    ("Mailpit inbox", ports::MAIL_UI, "mailpit"),
];

/// The ports of [`CHECKED`] and who holds each. Read-only: nothing
/// is stopped or reassigned (D15), and the engine's gate is not taken.
#[tauri::command]
pub async fn ports_check(engine: tauri::State<'_, Engine>) -> Result<Vec<PortInfo>, ErrorBody> {
    // A status that cannot be read means no service is known to be ours.
    let active: Vec<String> = read_status(&engine)
        .await
        .map(|status| {
            status
                .services
                .into_iter()
                .filter(|service| {
                    matches!(
                        service.state,
                        ServiceState::Starting | ServiceState::Running | ServiceState::Stopping
                    )
                })
                .map(|service| service.id.as_str().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let holders = run_blocking(|| Ok(CHECKED.map(|(_, port, _)| portcheck::holder(port)))).await?;
    Ok(CHECKED
        .into_iter()
        .zip(holders)
        .map(|((label, port, service), holder)| port_info(label, port, service, &active, holder))
        .collect())
}

/// One port's row. A listener of this user counts as CK Dev's while the
/// service that serves the port is active (an Nginx worker holds the
/// socket under another pid than the one the engine records, so pids are
/// not compared). A failed check is `unknown`, never a failed page.
fn port_info(
    label: &'static str,
    port: u16,
    service: &str,
    active: &[String],
    holder: Result<Holder, Error>,
) -> PortInfo {
    let ours = active.iter().any(|id| id == service);
    let (state, service, holder) = match holder {
        Ok(Holder::Free) => ("free", None, None),
        Ok(Holder::Process { .. } | Holder::ThisUser) if ours => {
            ("ck", Some(service.to_owned()), None)
        }
        Ok(Holder::Process { pid, program }) => {
            ("other", None, Some(format!("{program} (pid {pid})")))
        }
        Ok(Holder::ThisUser) => ("other", None, Some("a program of yours".to_owned())),
        Ok(Holder::OtherUser { uid, user }) => {
            let user = user.unwrap_or_else(|| uid.to_string());
            ("other", None, Some(format!("a program of user {user}")))
        }
        Err(_) => ("unknown", None, None),
    };
    PortInfo {
        label,
        port,
        state,
        service,
        holder,
    }
}

/// The `php` and `composer` commands in `~/.local/bin` (D44), as the
/// Settings page shows them.
#[derive(Debug, Serialize)]
pub struct ShimsInfo {
    dir: String,
    /// The folder is on this app's `PATH` (a new login puts it there).
    dir_on_path: bool,
    /// The `php` found first on `PATH`.
    first_php: Option<String>,
    tools: Vec<ShimToolInfo>,
}

/// One command's file.
#[derive(Debug, Serialize)]
pub struct ShimToolInfo {
    /// `php` or `composer`.
    tool: &'static str,
    /// `missing`, `ours` or `foreign` (a file or link that is not ours,
    /// left as it is).
    state: &'static str,
}

fn shims_info(status: ShimStatus) -> ShimsInfo {
    ShimsInfo {
        dir: status.dir.display().to_string(),
        dir_on_path: status.dir_on_path,
        first_php: status.first_php.map(|path| path.display().to_string()),
        tools: status
            .tools
            .into_iter()
            .map(|tool| ShimToolInfo {
                tool: tool.tool,
                state: match tool.state {
                    ShimState::Missing => "missing",
                    ShimState::Ours => "ours",
                    ShimState::Foreign => "foreign",
                },
            })
            .collect(),
    }
}

/// Whether our `php` and `composer` files are in `~/.local/bin`.
#[tauri::command]
pub fn shims_status() -> Result<ShimsInfo, ErrorBody> {
    let paths = current_paths()?;
    shims::status(&paths)
        .map(shims_info)
        .map_err(|error| body(&error))
}

/// Writes our `php` and `composer` files; a file that is not ours is left
/// alone and reported.
#[tauri::command]
pub fn shims_enable() -> Result<ShimsInfo, ErrorBody> {
    let paths = current_paths()?;
    shims::enable(&paths)
        .map(shims_info)
        .map_err(|error| body(&error))
}

/// Removes our `php` and `composer` files only.
#[tauri::command]
pub fn shims_disable() -> Result<ShimsInfo, ErrorBody> {
    let paths = current_paths()?;
    shims::disable(&paths)
        .map(shims_info)
        .map_err(|error| body(&error))
}

/// Opens the data folder in the file manager.
#[tauri::command]
pub fn data_open_folder(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    open_folder(&app, &paths.data)
}

/// Where the deb installs the dependency notices
/// (`build/notices/THIRD-PARTY-NOTICES.txt`, mapped in `tauri.conf.json`).
#[cfg(target_os = "linux")]
const NOTICES_FILE: &str = "/usr/share/doc/ck-dev/copyright";

/// Opens the third-party notices the package installed, in the desktop's
/// viewer for text files. Read-only: it takes no argument, follows no link
/// and never elevates.
#[cfg(target_os = "linux")]
#[tauri::command]
pub fn notices_open(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    use tauri_plugin_opener::OpenerExt;

    // A package upgraded under this window reads as "reopen CK Dev", not as
    // a program outside the package.
    ck_core::hosts::program_path().map_err(|error| body(&error))?;
    let file = notices_file(
        crate::update::packaged(),
        std::path::Path::new(NOTICES_FILE),
    )
    .map_err(|error| body(&error))?;
    // The window's message keeps only its first clause, so the path leads.
    app.opener()
        .open_path(NOTICES_FILE, None::<&str>)
        .map_err(|error| {
            body(&Error::Internal(format!(
                "read {} in a text editor: the desktop could not open it ({error})",
                file.display()
            )))
        })
}

/// Only the Linux deb ships the notices file so far (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn notices_open() -> Result<(), ErrorBody> {
    Err(body(&Error::Internal(
        "the third-party notices are packaged with the Linux deb only".to_owned(),
    )))
}

/// The notices file to open: only for a window started from the package
/// (a development build would show the installed version's notices, not
/// its own), and only when `file` is a regular file itself, never a link.
#[cfg(target_os = "linux")]
fn notices_file(packaged: bool, file: &std::path::Path) -> Result<&std::path::Path, Error> {
    if !packaged {
        return Err(Error::Internal(
            "this CK Dev was not started from its package, so it has no notices file; \
             the source keeps them in build/notices/THIRD-PARTY-NOTICES.txt"
                .to_owned(),
        ));
    }
    match std::fs::symlink_metadata(file) {
        Ok(meta) if meta.file_type().is_file() => Ok(file),
        Ok(_) => Err(Error::Internal(format!(
            "{} is a link or a folder, so the third-party notices are not opened",
            file.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(Error::Internal(format!(
                "{} is missing, so the third-party notices cannot open; reinstall the CK \
                 Dev package",
                file.display()
            )))
        }
        Err(error) => Err(Error::Internal(format!(
            "cannot read the third-party notices at {}: {error}",
            file.display()
        ))),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The notices open only from the package, as the fixed deb path, and
    /// only as a regular file: a missing file, a link or a folder is
    /// refused.
    #[test]
    fn the_notices_open_only_as_the_packaged_regular_file() {
        // The deb's file map puts the notices at this path.
        assert!(include_str!("../tauri.conf.json").contains(&format!("\"{NOTICES_FILE}\":")));
        let root = std::env::temp_dir().join(format!("ck-desktop-notices-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("copyright");
        std::fs::write(&file, b"MIT License").unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();

        assert_eq!(notices_file(true, &file).unwrap(), file.as_path());
        assert!(notices_file(false, &file).is_err());
        assert!(notices_file(true, &root.join("missing")).is_err());
        assert!(notices_file(true, &link).is_err());
        assert!(notices_file(true, &root).is_err());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
