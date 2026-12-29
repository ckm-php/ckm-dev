//! The window's settings: `<data>/state/settings.json`.
//!
//! ```json
//! {"close_to_tray":true,"restore_at_login":true,"terminal":"konsole","terminal_commands":false,"theme":"system"}
//! ```
//!
//! - **`terminal`** is written only when it is not [`TERMINAL_SYSTEM`], and
//!   **`terminal_commands`** only when it is off, so an app version from
//!   before either field can still read the file while it holds the
//!   default.
//! - **The page's save** ([`save_from_page`]) keeps both of those as
//!   stored: each has its own command. A file that exists but cannot be
//!   read fails the save, so a damaged file never turns the terminal
//!   commands back on.
//! - **Missing file or field:** its default ([`Settings::default`]), so a
//!   first run and an older file both read.
//! - **Unknown field:** refused, like every store the app keeps.
//! - **Writes** are atomic ([`layout::write_atomic`]), and every change is
//!   one [`update`]: load, change and save under one lock for the whole
//!   process, so two writers (the page's save and the terminal commands
//!   switch) never put back each other's old value. The lock is per
//!   process: the app and a `ck` command are not serialised against each
//!   other.
//!
//! Start at login is not stored here: it is whether the autostart entry
//! exists (the `autostart` module), so the file and the switch never
//! disagree.

use std::fs;
use std::io;
use std::sync::{Mutex, PoisonError};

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
    /// `php`, `composer` and the other tools by their own names in every
    /// terminal (the `launchers` module); on by default.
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

/// Held from the load to the save of every [`update`].
static WRITE: Mutex<()> = Mutex::new(());

/// Loads the settings, lets `change` edit them and stores the result when
/// it differs, all under one lock; returns them as stored. A file that
/// cannot be read or parsed is an error, and nothing is written.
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

/// Stores `settings`, creating the data folder privately first. Only
/// [`update`] calls it, under the lock.
fn save(paths: &Paths, settings: &Settings) -> Result<()> {
    layout::ensure(paths)?;
    let encode = |e: serde_json::Error| Error::Internal(format!("cannot encode the settings: {e}"));
    let mut value = serde_json::to_value(settings).map_err(encode)?;
    // Not `skip_serializing_if`: the window is sent the same struct whole.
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

/// Stores what the Settings page sent and returns it as stored. The
/// terminal and the terminal commands switch are kept as stored: they
/// change only through their own commands, so a page that sends an older
/// or missing value never resets them. A missing file keeps their
/// defaults; one that cannot be read or parsed is an error, and nothing is
/// written.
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

        // No file: the defaults, and nothing is created.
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

        // A save creates the private folders and writes the lowercase words.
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

        // A chosen terminal is kept in the file.
        let chosen = Settings {
            terminal: "konsole".to_owned(),
            ..chosen
        };
        save(&paths, &chosen).unwrap();
        assert_eq!(stored()["terminal"], "konsole");
        assert_eq!(load(&paths).unwrap(), chosen);

        // The terminal commands switch is stored only when off.
        let off = Settings {
            terminal_commands: false,
            ..chosen.clone()
        };
        save(&paths, &off).unwrap();
        assert_eq!(stored()["terminal_commands"], false);
        assert_eq!(load(&paths).unwrap(), off);

        // The page's save keeps the stored terminal and switch, whatever
        // it sends.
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

        // A file written before a field existed reads that field's default.
        fs::write(paths.settings_file(), br#"{"theme":"light"}"#).unwrap();
        assert_eq!(
            load(&paths).unwrap(),
            Settings {
                theme: Theme::Light,
                ..Settings::default()
            }
        );

        // An unknown field or theme word is an error, never a silent
        // default, and the page's save then writes nothing.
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

    /// Writers on several threads never lose each other's change: each
    /// update counts one up in the stored terminal word, and the page's
    /// saves in between never put an older count or switch back.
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
