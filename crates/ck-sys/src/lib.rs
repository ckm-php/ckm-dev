//! Safe wrappers over OS calls. The only crate where `unsafe` is allowed (D22): each function opts
//! in and every block has a `SAFETY:` comment.

#[cfg(unix)]
pub mod unix;

#[cfg(target_os = "linux")]
pub mod linux_env;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(windows)]
pub mod windows;

#[cfg(any(windows, test))]
mod session_end;
