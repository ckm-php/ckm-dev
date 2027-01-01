//! The window's settings (`state/settings.json`). `terminal` and `terminal_commands` are written
//! only when not default, so older app versions can read the file. Unknown fields are refused;
//! every change goes through [`update`] under a process-wide lock.

use std::fs;
use std::io;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

/// The stored word for "the system order" of terminals.
pub const TERMINAL_SYSTEM: &str = "system";

/// The window's colour scheme.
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
    /// Only when a tray exists.
    pub close_to_tray: bool,
    pub theme: Theme,
    /// A login launch (`--background`) restores the services like a normal launch.
    pub restore_at_login: bool,
    pub terminal: String,
    /// On by default.
    pub terminal_commands: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            theme: Theme::System,
            restore_at_login: true,
            terminal: TERMINAL_SYSTEM.to_owned(),
            terminal_commands: true,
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

static WRITE: Mutex<()> = Mutex::new(());

/// Load, change, save under one lock; an unreadable file is an error and nothing is written.
pub fn update(paths: &Paths, change: impl FnOnce(&mut Settings)) -> Result<Settings> {
    let _one = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let stored = load(paths)?;
    let mut changed = stored.clone();
    change(&mut changed);
    if changed != stored {
        save(paths, &changed)?;
    }
    Ok(changed)
}

/// Only [`update`] calls it.
fn save(paths: &Paths, settings: &Settings) -> Result<()> {
    layout::ensure(paths)?;
    let encode = |e: serde_json::Error| Error::Internal(format!("cannot encode the settings: {e}"));
    let mut value = serde_json::to_value(settings).map_err(encode)?;
    // Not `skip_serializing_if`: the window gets the same struct whole.
    if let Some(fields) = value.as_object_mut() {
        if settings.terminal == TERMINAL_SYSTEM {
            fields.remove("terminal");
        }
        if settings.terminal_commands {
            fields.remove("terminal_commands");
        }
    }
    let mut bytes = serde_json::to_vec(&value).map_err(encode)?;
    bytes.push(b'\n');
    layout::write_atomic(&paths.settings_file(), &bytes)
}

/// Saves the Settings page, keeping the terminal and switch as stored so an older page never resets
/// them.
pub fn save_from_page(paths: &Paths, page: Settings) -> Result<Settings> {
    update(paths, |stored| {
        *stored = Settings {
            terminal: std::mem::take(&mut stored.terminal),
            terminal_commands: stored.terminal_commands,
            ..page
        };
    })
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

        let defaults = load(&paths).unwrap();
        assert_eq!(
            defaults,
            Settings {
                close_to_tray: true,
                theme: Theme::System,
                restore_at_login: true,
                terminal: TERMINAL_SYSTEM.to_owned(),
                terminal_commands: true,
            }
        );
        assert!(!paths.data.exists());

        let stored = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(paths.settings_file()).unwrap()).unwrap()
        };
        let chosen = Settings {
            close_to_tray: false,
            theme: Theme::Dark,
            restore_at_login: false,
            terminal: TERMINAL_SYSTEM.to_owned(),
            terminal_commands: true,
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

        let chosen = Settings {
            terminal: "konsole".to_owned(),
            ..chosen
        };
        save(&paths, &chosen).unwrap();
        assert_eq!(stored()["terminal"], "konsole");
        assert_eq!(load(&paths).unwrap(), chosen);

        let off = Settings {
            terminal_commands: false,
            ..chosen.clone()
        };
        save(&paths, &off).unwrap();
        assert_eq!(stored()["terminal_commands"], false);
        assert_eq!(load(&paths).unwrap(), off);

        let page = Settings {
            theme: Theme::Light,
            terminal: TERMINAL_SYSTEM.to_owned(),
            terminal_commands: true,
            ..off.clone()
        };
        let saved = save_from_page(&paths, page).unwrap();
        assert_eq!(
            saved,
            Settings {
                theme: Theme::Light,
                ..off.clone()
            }
        );
        assert_eq!(load(&paths).unwrap(), saved);

        fs::write(paths.settings_file(), br#"{"theme":"light"}"#).unwrap();
        assert_eq!(
            load(&paths).unwrap(),
            Settings {
                theme: Theme::Light,
                ..Settings::default()
            }
        );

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
            assert!(
                matches!(
                    save_from_page(&paths, Settings::default()),
                    Err(Error::BadFile { .. })
                ),
                "{text} was overwritten"
            );
            assert_eq!(fs::read_to_string(paths.settings_file()).unwrap(), text);
        }
    }

    #[test]
    fn updates_on_several_threads_lose_no_change() {
        let root = TempDir::new("settings-update");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        update(&paths, |stored| {
            stored.terminal = "0".to_owned();
            stored.terminal_commands = false;
        })
        .unwrap();
        const EACH: usize = 50;
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..EACH {
                        update(&paths, |stored| {
                            let count: usize = stored.terminal.parse().unwrap();
                            stored.terminal = (count + 1).to_string();
                        })
                        .unwrap();
                    }
                });
            }
            scope.spawn(|| {
                for round in 0..EACH {
                    let theme = if round % 2 == 0 {
                        Theme::Dark
                    } else {
                        Theme::Light
                    };
                    save_from_page(
                        &paths,
                        Settings {
                            theme,
                            ..Settings::default()
                        },
                    )
                    .unwrap();
                }
            });
        });
        let stored = load(&paths).unwrap();
        assert_eq!(stored.terminal, (2 * EACH).to_string());
        assert!(!stored.terminal_commands);
    }
}
