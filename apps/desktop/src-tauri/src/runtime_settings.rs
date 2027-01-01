//! The runtime dialog's settings commands: each PHP line's form, the Nginx
//! and MySQL basics, PostgreSQL's password, and the read-only config viewer.
//! The window sends a line, a service name or a config id, never a path.
//!
//! A save goes through `restart::apply_settings` under the engine's gate:
//! the store is written, the engine restarts, and the settings are kept
//! only when their check passes; otherwise the previous ones come back and
//! the error says why.
//!
//! PostgreSQL's and MySQL's passwords apply without a restart instead
//! (`postgresql_auth::apply_running`, `mysql_auth::apply_running`), also
//! under the gate, and are never stored or logged: the window gets one
//! once from Generate, or sends the one the user typed.
//!
//! PHP-FPM is Linux only so far (D26), so on another OS the PHP commands
//! and the PHP configs answer "not supported on this OS yet"; both
//! passwords answer the same on Windows, which has no private database
//! socket.

use ck_core::config_view::{self, ConfigId, ConfigText};
use ck_core::password::{Change, Password, PasswordStatus};
use ck_core::php_settings::PhpCheckTarget;
use ck_core::service::RestartReport;
use ck_core::service::restart::{self, SettingsChange};
use ck_core::service_settings::{self, Service, ServiceSettings, ServiceSettingsInfo};
use ck_core::{Error, ErrorBody, Paths};
use ck_core::{mysql_auth, postgresql_auth};

use crate::{Engine, body, current_paths, live, run_blocking, run_engine};

#[cfg(target_os = "linux")]
use ck_core::php_settings;
use ck_core::php_settings::{PhpSettings, PhpSettingsInfo};

/// One PHP line's form: what the user set, the defaults and its extensions.
#[cfg(target_os = "linux")]
#[tauri::command]
pub async fn php_settings_get(line: String) -> Result<PhpSettingsInfo, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || php_settings::info(&paths, &line)).await
}

/// Saves one PHP line's settings and applies them ([`apply`]); answers the
/// line's form as it is now kept.
#[cfg(target_os = "linux")]
#[tauri::command]
pub async fn php_settings_save(
    engine: tauri::State<'_, Engine>,
    line: String,
    settings: PhpSettings,
) -> Result<PhpSettingsInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    run_engine(move || async move {
        let change = SettingsChange::Php {
            line: line.clone(),
            settings,
        };
        apply(&paths, &change).await?;
        php_settings::info(&paths, &line)
    })
    .await
}

#[cfg(not(target_os = "linux"))]
fn linux_only(what: &str) -> ErrorBody {
    body(&Error::Internal(format!(
        "{what} is not supported on this OS yet (D26)"
    )))
}

/// PHP-FPM is Linux only so far (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn php_settings_get(line: String) -> Result<PhpSettingsInfo, ErrorBody> {
    let _ = line;
    Err(linux_only("editing PHP's settings"))
}

/// PHP-FPM is Linux only so far (D26).
#[cfg(not(target_os = "linux"))]
#[tauri::command]
pub fn php_settings_save(
    line: String,
    settings: PhpSettings,
) -> Result<PhpSettingsInfo, ErrorBody> {
    let _ = (line, settings);
    Err(linux_only("editing PHP's settings"))
}

/// The Nginx or MySQL basics: what the user set and the defaults.
#[tauri::command]
pub async fn service_settings_get(name: String) -> Result<ServiceSettingsInfo, ErrorBody> {
    let service: Service = name.parse().map_err(|error| body(&error))?;
    let paths = current_paths()?;
    run_blocking(move || service_settings::load(&paths, service).map(ServiceSettings::info)).await
}

/// Saves the Nginx or MySQL basics (`{"name":"nginx","settings":{...}}`)
/// and applies them ([`apply`]); answers them as they are now kept.
#[tauri::command]
pub async fn service_settings_save(
    engine: tauri::State<'_, Engine>,
    settings: ServiceSettings,
) -> Result<ServiceSettingsInfo, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    let service = settings.service();
    run_engine(move || async move {
        apply(&paths, &SettingsChange::Service(settings)).await?;
        service_settings::load(&paths, service).map(ServiceSettings::info)
    })
    .await
}

/// `restart::apply_settings` on the real engine. A change that was kept
/// while another service did not come back is an error that says so.
async fn apply(paths: &Paths, change: &SettingsChange) -> Result<(), Error> {
    let report =
        restart::apply_settings(&mut live(paths), paths, change, PhpCheckTarget::run).await?;
    match report.as_ref().and_then(RestartReport::problem) {
        None => Ok(()),
        Some(problem) => Err(Error::Internal(format!(
            "The settings are applied, but the engine did not fully come back: {problem}"
        ))),
    }
}

/// Whether 127.0.0.1 asks for PostgreSQL's password, and why it cannot be
/// changed here when it cannot.
#[tauri::command]
pub async fn postgresql_password_status() -> Result<PasswordStatus, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || postgresql_auth::status(&paths)).await
}

/// Sets PostgreSQL's password on 127.0.0.1 while PostgreSQL runs; the
/// previous login comes back when the check fails.
#[tauri::command]
pub async fn postgresql_password_set(
    engine: tauri::State<'_, Engine>,
    password: String,
) -> Result<PasswordStatus, ErrorBody> {
    let password = Password::new(password).map_err(|invalid| body(&Error::from(invalid)))?;
    change_postgresql_password(engine, Change::Set(password)).await
}

/// Asks for no password on 127.0.0.1 again, and removes it.
#[tauri::command]
pub async fn postgresql_password_clear(
    engine: tauri::State<'_, Engine>,
) -> Result<PasswordStatus, ErrorBody> {
    change_postgresql_password(engine, Change::Clear).await
}

/// A new random password for the form to show once; nothing is changed or
/// kept.
#[tauri::command]
pub fn postgresql_password_generate() -> Result<String, ErrorBody> {
    Password::generate()
        .map(|password| password.as_str().to_owned())
        .map_err(|error| body(&error))
}

async fn change_postgresql_password(
    engine: tauri::State<'_, Engine>,
    change: Change,
) -> Result<PasswordStatus, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    run_engine(move || async move {
        postgresql_auth::apply_running(&mut live(&paths), &paths, &change).await?;
        postgresql_auth::status(&paths)
    })
    .await
}

/// Whether 127.0.0.1 asks for MySQL root's password, and why it cannot be
/// changed here when it cannot.
#[tauri::command]
pub async fn mysql_password_status() -> Result<PasswordStatus, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || mysql_auth::status(&paths)).await
}

/// Sets MySQL root's password on 127.0.0.1 while MySQL runs; the previous
/// login comes back when the check fails. Generate is
/// [`postgresql_password_generate`]: the rule is the same.
#[tauri::command]
pub async fn mysql_password_set(
    engine: tauri::State<'_, Engine>,
    password: String,
) -> Result<PasswordStatus, ErrorBody> {
    let password = Password::new(password).map_err(|invalid| body(&Error::from(invalid)))?;
    change_mysql_password(engine, Change::Set(password)).await
}

/// Asks for no password on 127.0.0.1 again, and removes it.
#[tauri::command]
pub async fn mysql_password_clear(
    engine: tauri::State<'_, Engine>,
) -> Result<PasswordStatus, ErrorBody> {
    change_mysql_password(engine, Change::Clear).await
}

async fn change_mysql_password(
    engine: tauri::State<'_, Engine>,
    change: Change,
) -> Result<PasswordStatus, ErrorBody> {
    let _gate = engine.gate.lock().await;
    let paths = current_paths()?;
    run_engine(move || async move {
        mysql_auth::apply_running(&mut live(&paths), &paths, &change).await?;
        mysql_auth::status(&paths)
    })
    .await
}

/// One generated config, read-only, by id.
#[tauri::command]
pub async fn config_view(id: String) -> Result<ConfigText, ErrorBody> {
    let id: ConfigId = id.parse().map_err(|error| body(&error))?;
    #[cfg(not(target_os = "linux"))]
    if matches!(id, ConfigId::PhpIni(_) | ConfigId::PhpFpm(_)) {
        return Err(linux_only("showing PHP's config"));
    }
    let paths = current_paths()?;
    run_blocking(move || config_view::read(&paths, &id)).await
}
