//! Core library shared by the `ck` command and the desktop app.

pub mod adminer;
pub mod app_instance;
pub mod app_update;
pub mod autostart;
pub mod branding;
pub mod catalog;
pub mod certs;
pub mod client;
pub mod config;
pub mod config_view;
pub mod download;
pub mod error;
pub mod extract;
pub mod hosts;
pub mod install;
pub mod ipc;
pub mod launchers;
pub mod layout;
pub mod logs;
pub mod mysql_auth;
pub mod password;
pub mod paths;
mod php_manifest;
pub mod php_settings;
pub mod portcheck;
pub mod ports;
pub mod postgresql_auth;
mod proc_run;
pub mod runtime;
pub mod runtime_kinds;
pub mod service;
pub mod service_settings;
pub mod settings;
/// Linux only.
#[cfg(target_os = "linux")]
pub mod setup;
pub mod site;
pub mod supervisor;
/// The system trust store: Linux only so far (D26).
#[cfg(target_os = "linux")]
pub mod trust;
pub mod uninstall;
pub mod upgrade;
pub mod version;

#[cfg(test)]
mod test_support;

pub use error::{Error, ErrorBody, ErrorCode, Result};
pub use paths::Paths;
