//! The Settings page's commands: the stored settings, start at login, the
//! port check and Open data folder. Theme, close to tray and "bring
//! services back at login" are `ck_core::settings`; start at login is the
//! autostart entry itself (`ck_core::autostart`).

use ck_core::portcheck::{self, Holder};
use ck_core::service::ServiceState;
use ck_core::settings::{self, Settings};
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

/// Stores the page's settings and returns them as stored.
#[tauri::command]
pub fn settings_set(settings: Settings) -> Result<Settings, ErrorBody> {
    let paths = current_paths()?;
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

/// Opens the data folder in the file manager.
#[tauri::command]
pub fn data_open_folder(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    let paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    open_folder(&app, &paths.data)
}
