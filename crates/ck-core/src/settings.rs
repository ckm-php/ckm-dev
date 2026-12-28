//! The window's settings: `<data>/state/settings.json`.
//!
//! ```json
//! {"close_to_tray":true,"restore_at_login":true,"terminal":"konsole","theme":"system"}
//! ```
//!
//! - **`terminal`** is written only when it is not [`TERMINAL_SYSTEM`], so an
//!   app version from before the field can still read the file.
//! - **Missing file or field:** its default ([`Settings::default`]), so a
//!   first run and an older file both read.
//! - **Unknown field:** refused, like every store the app keeps.
//! - **Writes** are atomic ([`layout::write_atomic`]).
//!
//! Start at login is not stored here: it is whether the autostart entry
//! exists (the `autostart` module), so the file and the switch never
//! disagree.

use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// The stored word for "the system order" of terminals.
pub const TERMINAL_SYSTEM: &str = "system";

/// The window's colour scheme. `System` follows the desktop's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// Everything the Settings page stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Closing the window hides it in the tray (only when a tray exists).
    pub close_to_tray: bool,
    pub theme: Theme,
    /// A launch at login (`--background`) brings back the services the
    /// user last left running, like a normal launch.
    pub restore_at_login: bool,
    /// Open terminal's terminal: `system` (the system order) or one id of
    /// the desktop's list; an unknown id or one not installed reads as
    /// `system`.
    pub terminal: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            theme: Theme::System,
            restore_at_login: true,
            terminal: TERMINAL_SYSTEM.to_owned(),
        }
    }
}

/// The stored settings, or the defaults when the file does not exist.
pub fn load(paths: &Paths) -> Result<Settings> {
    let path = paths.settings_file();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    serde_json::from_slice(&bytes).map_err(|source| Error::BadFile { path, source })
}

/// Stores `settings`, creating the data folder privately first.
pub fn save(paths: &Paths, settings: &Settings) -> Result<()> {
    layout::ensure(paths)?;
    let encode = |e: serde_json::Error| Error::Internal(format!("cannot encode the settings: {e}"));
    let mut value = serde_json::to_value(settings).map_err(encode)?;
    // Not `skip_serializing_if`: the window is sent the same struct whole.
    if settings.terminal == TERMINAL_SYSTEM
        && let Some(fields) = value.as_object_mut()
    {
        fields.remove("terminal");
    }
    let mut bytes = serde_json::to_vec(&value).map_err(encode)?;
    bytes.push(b'\n');
    layout::write_atomic(&paths.settings_file(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    #[test]
    fn missing_values_default_unknown_ones_are_refused_and_a_save_reads_back() {
        let root = TempDir::new("settings");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };

        // No file: the defaults, and nothing is created.
        let defaults = load(&paths).unwrap();
        assert_eq!(
            defaults,
            Settings {
                close_to_tray: true,
                theme: Theme::System,
                restore_at_login: true,
                terminal: TERMINAL_SYSTEM.to_owned(),
            }
        );
        assert!(!paths.data.exists());

        // A save creates the private folders and writes the lowercase words.
        let stored = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(paths.settings_file()).unwrap()).unwrap()
        };
        let chosen = Settings {
            close_to_tray: false,
            theme: Theme::Dark,
            restore_at_login: false,
            terminal: TERMINAL_SYSTEM.to_owned(),
        };
        save(&paths, &chosen).unwrap();
        assert_eq!(
            stored(),
            serde_json::json!({
                "close_to_tray": false,
                "theme": "dark",
                "restore_at_login": false,
            })
        );
        assert_eq!(load(&paths).unwrap(), chosen);

        // A chosen terminal is kept in the file.
        let chosen = Settings {
            terminal: "konsole".to_owned(),
            ..chosen
        };
        save(&paths, &chosen).unwrap();
        assert_eq!(stored()["terminal"], "konsole");
        assert_eq!(load(&paths).unwrap(), chosen);

        // A file written before a field existed reads that field's default.
        fs::write(paths.settings_file(), br#"{"theme":"light"}"#).unwrap();
        assert_eq!(
            load(&paths).unwrap(),
            Settings {
                theme: Theme::Light,
                ..Settings::default()
            }
        );

        // An unknown field or theme word is an error, never a silent default.
        for text in [
            r#"{"theme":"light","start_hidden":true}"#,
            r#"{"theme":"Dark"}"#,
            "not json",
        ] {
            fs::write(paths.settings_file(), text).unwrap();
            assert!(
                matches!(load(&paths), Err(Error::BadFile { .. })),
                "{text} was accepted"
            );
        }
    }
}
