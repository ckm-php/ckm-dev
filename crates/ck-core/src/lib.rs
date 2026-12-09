//! Core library shared by the `ck` command and the desktop app.

pub mod branding;
pub mod catalog;
pub mod certs;
pub mod client;
pub mod config;
pub mod download;
pub mod error;
pub mod extract;
pub mod hosts;
pub mod install;
pub mod ipc;
pub mod layout;
pub mod paths;
pub mod ports;
pub mod runtime;
pub mod service;
/// The combined hosts-and-trust helper: Linux only, like the two it joins.
#[cfg(target_os = "linux")]
pub mod setup;
pub mod site;
pub mod supervisor;
/// The system trust store: Linux only this round (D26). The profile check
/// and the helpers that call it are Linux commands too.
#[cfg(target_os = "linux")]
pub mod trust;

#[cfg(test)]
mod test_support;

pub use error::{Error, ErrorBody, ErrorCode, Result};
pub use paths::Paths;
