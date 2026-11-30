//! The Linux desktop's startup environment (D26).
//!
//! Snap-packaged terminals (VS Code and others) export GTK and GIO paths
//! into every child they launch: a GTK app started from such a terminal
//! loads the snap's older glibc-linked modules and crashes, and reads its
//! GNOME schemas from the snap instead of the system. GTK3's Wayland
//! backend additionally reads an xsettings key that modern GNOME has
//! removed, and that read is fatal — which is why Tauri's own Linux
//! packaging pins the X11 backend for every launch.
//!
//! This module only **reads** the environment and decides. The fix itself
//! is a restart through a `Command` with a clean child environment
//! (`ck-desktop`'s `restart_sanitized`): safe Rust all the way, no
//! process-global mutation, and a clean session's own values survive,
//! because only keys whose values hold a snap mount path are dropped.

/// The variables snap terminals inject into their children.
pub const TAINTED_ENV_KEYS: &[&str] = &[
    "GTK_PATH",
    "GTK_MODULES",
    "GTK_EXE_PREFIX",
    "GTK_IM_MODULE_FILE",
    "GIO_MODULE_DIR",
    "GSETTINGS_SCHEMA_DIR",
    "LOCPATH",
    "XDG_DATA_DIRS",
];

/// Whether `key` is one this module checks. Pure, so tests cover the list
/// without reading the process environment.
pub fn is_tainted_env_key(key: &str) -> bool {
    TAINTED_ENV_KEYS.contains(&key)
}

/// Whether a variable value holds a snap mount path (`/snap/…`, including
/// the home-relative `~/snap/…` form). Ubuntu's own
/// `/var/lib/snapd/desktop` in `XDG_DATA_DIRS` is clean: `snapd` does not
/// contain `/snap/`. A value that is not valid UTF-8 counts as tainted,
/// because it cannot be inspected.
pub fn is_snap_tainted(value: &std::ffi::OsStr) -> bool {
    value.to_str().is_none_or(|text| text.contains("/snap/"))
}

/// Whether the key must be dropped from a child environment: set, and
/// either snap-tainted or not inspectable as UTF-8.
pub fn key_needs_removal(key: &str) -> bool {
    match std::env::var_os(key) {
        Some(value) => is_snap_tainted(&value),
        None => false,
    }
}

/// Whether this process should restart through a clean child environment
/// before any GTK code runs: a snap-tainted variable is present, or the
/// X11 backend is not pinned yet (GTK3's Wayland backend is unusable on
/// modern GNOME, so every Linux launch pins X11, exactly as Tauri's own
/// Linux packaging does).
///
/// The child environment is built with `Command`: keys pass through unless
/// [`key_needs_removal`] says otherwise, so a clean session keeps its own
/// values, including a non-default `XDG_DATA_DIRS`.
pub fn needs_sanitized_restart() -> bool {
    if TAINTED_ENV_KEYS.iter().any(|key| key_needs_removal(key)) {
        return true;
    }
    std::env::var_os("GDK_BACKEND") != Some(std::ffi::OsString::from("x11"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list is exact: every snap-tainted name the round 19 acceptance
    /// found, and nothing a clean session needs. `PATH`, `HOME`,
    /// `DISPLAY`, `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and `GDK_BACKEND`
    /// must survive.
    #[test]
    fn the_tainted_family_is_exact() {
        assert_eq!(TAINTED_ENV_KEYS.len(), 8);
        for key in [
            "GTK_PATH",
            "GTK_MODULES",
            "GTK_EXE_PREFIX",
            "GTK_IM_MODULE_FILE",
            "GIO_MODULE_DIR",
            "GSETTINGS_SCHEMA_DIR",
            "LOCPATH",
            "XDG_DATA_DIRS",
        ] {
            assert!(TAINTED_ENV_KEYS.contains(&key), "{key}");
        }
        for clean in [
            "PATH",
            "HOME",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "GDK_BACKEND",
            "GDK_BACKEND_VSCODE_SNAP_ORIG",
        ] {
            assert!(!TAINTED_ENV_KEYS.contains(&clean), "{clean}");
        }
    }

    #[test]
    fn is_tainted_env_key_agrees_with_the_list() {
        assert!(is_tainted_env_key("GTK_PATH"));
        assert!(is_tainted_env_key("LOCPATH"));
        assert!(!is_tainted_env_key("GTK_THEME"));
        assert!(!is_tainted_env_key(""));
    }

    /// A snap mount path is tainted in both forms; the system's own snapd
    /// integration path is not; a non-UTF-8 value cannot be inspected and
    /// counts as tainted.
    #[test]
    #[cfg(target_os = "linux")]
    fn snap_tainted_values_are_told_apart_from_clean_ones() {
        use std::os::unix::ffi::OsStrExt;

        assert!(is_snap_tainted(std::ffi::OsStr::new(
            "/snap/code/281/usr/lib/x86_64-linux-gnu/gtk-3.0"
        )));
        assert!(is_snap_tainted(std::ffi::OsStr::new(
            "/home/setmawhtay/snap/code/281/.local/share/glib-2.0/schemas"
        )));
        assert!(!is_snap_tainted(std::ffi::OsStr::new(
            "/usr/local/share:/usr/share:/var/lib/snapd/desktop"
        )));
        assert!(!is_snap_tainted(std::ffi::OsStr::new(
            "/etc/fonts:fontconfig"
        )));
        assert!(is_snap_tainted(std::ffi::OsStr::from_bytes(
            b"/clean/\xff\xfe"
        )));
    }
}
