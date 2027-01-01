//! The Linux desktop's startup environment (D26): snap terminals inject GTK and GIO paths that
//! crash a GTK app, and GTK3 needs X11. This only reads and decides; `ck-desktop` restarts with a
//! clean environment.

/// The variables snap terminals inject into children.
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

/// Whether `key` is one this module checks.
pub fn is_tainted_env_key(key: &str) -> bool {
    TAINTED_ENV_KEYS.contains(&key)
}

/// `/snap/` paths count; `/var/lib/snapd/desktop` is clean. Non-UTF-8 counts too.
pub fn is_snap_tainted(value: &std::ffi::OsStr) -> bool {
    value.to_str().is_none_or(|text| text.contains("/snap/"))
}

/// Whether to drop `key` from a child environment: snap-tainted or not UTF-8.
pub fn key_needs_removal(key: &str) -> bool {
    match std::env::var_os(key) {
        Some(value) => is_snap_tainted(&value),
        None => false,
    }
}

/// True when a tainted variable is present or X11 is not pinned yet (GTK3's Wayland backend is
/// broken on modern GNOME).
pub fn needs_sanitized_restart() -> bool {
    if TAINTED_ENV_KEYS.iter().any(|key| key_needs_removal(key)) {
        return true;
    }
    std::env::var_os("GDK_BACKEND") != Some(std::ffi::OsString::from("x11"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list is exact: nothing a clean session needs may be on it.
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
