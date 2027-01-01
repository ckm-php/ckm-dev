//! Settings and About commands: stored settings (`ck_core::settings`), terminal commands
//! (`ck_core::launchers`), start at login (the autostart entry), ports, data folder, notices.

use std::sync::PoisonError;

use ck_core::launchers::{self, Status};
use ck_core::paths::Paths;
use ck_core::portcheck::{self, Holder};
use ck_core::runtime_kinds;
use ck_core::service::ServiceState;
use ck_core::settings::{self, Settings};
use ck_core::{Error, ErrorBody, autostart, hosts, layout};
use serde::Serialize;

use crate::{Engine, Shell, body, current_paths, open_folder, read_status, run_blocking};

/// The Settings page in one read.
#[derive(Debug, Serialize)]
pub struct SettingsInfo {
    settings: Settings,
    /// Autostart entry exists, is ours and enabled.
    start_at_login: bool,
    /// Linux only so far (D26).
    start_at_login_supported: bool,
    tray: bool,
}

/// One port the engine needs and who holds it.
#[derive(Debug, Serialize)]
pub struct PortInfo {
    label: &'static str,
    port: u16,
    /// `free`, `ck`, `other` or `unknown`.
    state: &'static str,
    service: Option<String>,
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

/// Keeps the stored terminal and command switch, so an older page never resets them.
#[tauri::command]
pub fn settings_set(settings: Settings) -> Result<Settings, ErrorBody> {
    let paths = current_paths()?;
    settings::save_from_page(&paths, settings).map_err(|error| body(&error))
}

/// The running file must not have been replaced.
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

/// Labels key the window's rows, so each is distinct.
fn checked_ports() -> Vec<(&'static str, u16, &'static str)> {
    runtime_kinds::ALL
        .iter()
        .flat_map(|runtime| {
            runtime
                .ports
                .iter()
                .map(|(label, port)| (*label, *port, runtime.name))
        })
        .collect()
}

/// Read only: nothing stopped or reassigned (D15), and no engine gate.
#[tauri::command]
pub async fn ports_check(engine: tauri::State<'_, Engine>) -> Result<Vec<PortInfo>, ErrorBody> {
    // Unreadable status: nothing is known to be ours.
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
    let checked = checked_ports();
    let numbers: Vec<u16> = checked.iter().map(|(_, port, _)| *port).collect();
    let holders = run_blocking(move || {
        Ok(numbers
            .into_iter()
            .map(portcheck::holder)
            .collect::<Vec<_>>())
    })
    .await?;
    Ok(checked
        .into_iter()
        .zip(holders)
        .map(|((label, port, service), holder)| port_info(label, port, service, &active, holder))
        .collect())
}

/// Our listener counts while its service is active (Nginx workers have other pids).
/// A failed check is `unknown`.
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

/// One reconcile at a time, so `~/.local/bin` is never written twice at once.
static TERMINAL_COMMANDS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// D47. Reads files and walks PATH, so it runs on the blocking executor.
#[tauri::command]
pub async fn terminal_commands_status() -> Result<Status, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || launchers::status(&paths)).await
}

/// The only way the switch changes; foreign files are left alone.
#[tauri::command]
pub async fn terminal_commands_set(enabled: bool) -> Result<Status, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || {
        let _one = TERMINAL_COMMANDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        launchers::set_enabled(&paths, enabled)
    })
    .await
}

/// Failures are logged and never stop the caller.
#[cfg(target_os = "linux")]
pub(crate) fn reconcile_terminal_commands(paths: &Paths, when: &str) {
    let _one = TERMINAL_COMMANDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Err(error) = launchers::reconcile(paths) {
        eprintln!("ck-desktop: the terminal commands were not updated {when}: {error}");
    }
}

/// Linux only so far (D26).
#[cfg(not(target_os = "linux"))]
pub(crate) fn reconcile_terminal_commands(paths: &Paths, when: &str) {
    let _ = (paths, when);
}

/// Opens the data folder in the file manager.
#[tauri::command]
pub fn data_open_folder(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    open_folder(&app, &paths.data)
}

/// Where the deb installs notices.
#[cfg(target_os = "linux")]
const NOTICES_FILE: &str = "/usr/share/doc/ck-dev/copyright";

/// No argument, no links, no elevation.
#[cfg(target_os = "linux")]
#[tauri::command]
pub fn notices_open(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    use tauri_plugin_opener::OpenerExt;

    // An upgrade underneath reads as "reopen CK Dev".
    ck_core::hosts::program_path().map_err(|error| body(&error))?;
    let file = notices_file(
        crate::update::packaged(),
        std::path::Path::new(NOTICES_FILE),
    )
    .map_err(|error| body(&error))?;
    // The window keeps only the first clause, so the path leads.
    app.opener()
        .open_path(NOTICES_FILE, None::<&str>)
        .map_err(|error| {
            body(&Error::Internal(format!(
                "read {} in a text editor: the desktop could not open it ({error})",
                file.display()
            )))
        })
}

/// Only the Linux deb ships notices (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn notices_open() -> Result<(), ErrorBody> {
    Err(body(&Error::Internal(
        "the third-party notices are packaged with the Linux deb only".to_owned(),
    )))
}

/// Only from the packaged app, so a dev build never shows another version's notices.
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

    #[test]
    fn the_notices_open_only_as_the_packaged_regular_file() {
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
