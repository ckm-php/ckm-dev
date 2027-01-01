//! Build-time product identity (D15). `tauri.conf.json` repeats `DISPLAY_NAME` and `APP_ID`; a test
//! fails if they drift.

/// Name shown to the user: window title, installer and macOS app name.
pub const DISPLAY_NAME: &str = "CK Dev";

/// Name of the command-line binary.
pub const COMMAND: &str = "ck";

/// Reverse-DNS application identifier.
pub const APP_ID: &str = "dev.ck.desktop";

/// Data folder name (D15); also names the IPC endpoint.
pub const DATA_DIR_NAME: &str = "ck-dev";

/// A debug build's data folder, so it never touches a release install's data (D21).
pub const DEBUG_DATA_DIR_NAME: &str = "ck-dev-debug";
