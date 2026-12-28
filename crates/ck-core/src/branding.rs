//! Build-time product identity (D15). Changing a value here needs a rebuild.
//!
//! `apps/desktop/src-tauri/tauri.conf.json` repeats `DISPLAY_NAME` and `APP_ID`,
//! because Tauri reads them from its config file; a test fails if they drift.

/// Name shown to the user: window title, installer and macOS app name.
pub const DISPLAY_NAME: &str = "CK Dev";

/// Name of the command-line binary.
pub const COMMAND: &str = "ck";

/// Reverse-DNS application identifier.
pub const APP_ID: &str = "dev.ck.desktop";

/// Data folder name inside the OS's local app-data folder (D15). It also names
/// the IPC endpoint.
pub const DATA_DIR_NAME: &str = "ck-dev";

/// Data folder name for a debug build that runs without a test profile (D21),
/// so development builds never touch a release install's data.
pub const DEBUG_DATA_DIR_NAME: &str = "ck-dev-debug";

/// The app version as the user reads it: `1.0.1` is shown as `1.00.001`, and
/// a longer part widens. Anything but a plain `X.Y.Z` is returned unchanged.
pub fn display_version(version: &str) -> String {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let parts: Vec<&str> = version.split('.').collect();
    match parts[..] {
        [major, minor, patch] if number(major) && number(minor) && number(patch) => {
            format!("{major}.{minor:0>2}.{patch:0>3}")
        }
        _ => version.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::display_version;

    #[test]
    fn a_plain_version_is_padded_and_anything_else_is_left_alone() {
        for (version, shown) in [
            ("1.0.1", "1.00.001"),
            ("1.1.0", "1.01.000"),
            ("2.0.0", "2.00.000"),
            ("1.100.1000", "1.100.1000"),
            ("0.0.0-mock", "0.0.0-mock"),
            ("1.0", "1.0"),
            ("1..0", "1..0"),
        ] {
            assert_eq!(display_version(version), shown, "{version}");
        }
    }
}
