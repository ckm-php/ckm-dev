//! The window's settings: `<data>/state/settings.json`.
//!
//! ```json
//! {"close_to_tray":true,"theme":"system","restore_at_login":true}
//! ```
//!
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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            theme: Theme::System,
            restore_at_login: true,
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
    let mut bytes = serde_json::to_vec(settings)
        .map_err(|e| Error::Internal(format!("cannot encode the settings: {e}")))?;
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
            }
        );
        assert!(!paths.data.exists());

        // A save creates the private folders and writes the lowercase words.
        let chosen = Settings {
            close_to_tray: false,
            theme: Theme::Dark,
            restore_at_login: false,
        };
        save(&paths, &chosen).unwrap();
        assert_eq!(
            fs::read_to_string(paths.settings_file()).unwrap(),
            "{\"close_to_tray\":false,\"theme\":\"dark\",\"restore_at_login\":false}\n"
        );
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
