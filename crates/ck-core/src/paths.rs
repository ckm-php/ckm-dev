//! Where ckm-dev keeps its data and the debug-only test profile (D21). The only module that reads
//! `CK_DEV_*` or calls `dirs`.

use std::ffi::{OsStr, OsString};
use std::path::{Component, PathBuf};

use serde::{Deserialize, Serialize};

use crate::branding::{APP_ID, DATA_DIR_NAME, DEBUG_DATA_DIR_NAME};
use crate::error::{Error, Result};

/// Debug builds only; absolute, with no `..`.
pub const HOME_VAR: &str = "CK_DEV_HOME";

/// Debug builds only; needs [`HOME_VAR`].
pub const DATA_VAR: &str = "CK_DEV_DATA";

/// Whether the running binary is a debug or a release build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildKind {
    Debug,
    Release,
}

impl BuildKind {
    /// Ask here rather than `cfg!(debug_assertions)`.
    pub const fn current() -> Self {
        if cfg!(debug_assertions) {
            Self::Debug
        } else {
            Self::Release
        }
    }
}

/// Whose folders a run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Standard,
    Isolated,
}

/// The resolved folders for this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `CK_DEV_HOME` in a test profile, else the user's home.
    pub home: PathBuf,
    pub data: PathBuf,
    pub profile: Profile,
}

impl Paths {
    /// Resolves from the environment and OS folders; creates nothing.
    pub fn current() -> Result<Self> {
        resolve(
            &Overrides::from_env(),
            BuildKind::current(),
            &OsDirs::from_system(),
        )
    }
}

impl Paths {
    /// The XDG autostart entry; under `<home>/.config` in a test profile, so tests never touch the
    /// real one.
    pub fn autostart_file(&self) -> Result<PathBuf> {
        let config = match self.profile {
            Profile::Isolated => self.home.join(".config"),
            Profile::Standard => dirs::config_dir().ok_or(Error::NoUserFolder("config"))?,
        };
        Ok(config.join("autostart").join(format!("{APP_ID}.desktop")))
    }

    /// The terminal commands' scripts, written only by `launchers`.
    pub fn launchers_dir(&self) -> PathBuf {
        self.data.join("launchers")
    }
}

/// The `CK_DEV_*` values, as read from the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub home: Option<OsString>,
    pub data: Option<OsString>,
}

impl Overrides {
    /// Reads `CK_DEV_HOME` and `CK_DEV_DATA`.
    pub fn from_env() -> Self {
        Self {
            home: std::env::var_os(HOME_VAR),
            data: std::env::var_os(DATA_VAR),
        }
    }
}

/// The OS folders that the normal layout builds on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsDirs {
    pub home: Option<PathBuf>,
    pub data_local: Option<PathBuf>,
}

impl OsDirs {
    /// Asks the OS through `dirs`.
    pub fn from_system() -> Self {
        Self {
            home: dirs::home_dir(),
            data_local: dirs::data_local_dir(),
        }
    }
}

/// Pure. Release ignores `env`. Debug with `CK_DEV_HOME` gives an isolated profile. Fails closed
/// with [`Error::BadOverride`](crate::Error::BadOverride) on a relative or `..` value, never
/// falling back to real folders.
pub fn resolve(env: &Overrides, build: BuildKind, os: &OsDirs) -> Result<Paths> {
    match build {
        BuildKind::Release => standard(os, DATA_DIR_NAME),
        BuildKind::Debug => match test_profile(env)? {
            Some(paths) => Ok(paths),
            None => standard(os, DEBUG_DATA_DIR_NAME),
        },
    }
}

fn standard(os: &OsDirs, dir_name: &str) -> Result<Paths> {
    let home = os.home.clone().ok_or(Error::NoUserFolder("home"))?;
    let data_local = os
        .data_local
        .as_deref()
        .ok_or(Error::NoUserFolder("local data"))?;
    Ok(Paths {
        home,
        data: data_local.join(dir_name),
        profile: Profile::Standard,
    })
}

fn test_profile(env: &Overrides) -> Result<Option<Paths>> {
    let Some(home) = &env.home else {
        return match env.data {
            Some(_) => Err(Error::BadOverride {
                var: DATA_VAR,
                reason: "is set without CK_DEV_HOME",
            }),
            None => Ok(None),
        };
    };
    let home = absolute(HOME_VAR, home)?;
    let data = match &env.data {
        Some(data) => absolute(DATA_VAR, data)?,
        None => home.join(DATA_DIR_NAME),
    };
    Ok(Some(Paths {
        home,
        data,
        profile: Profile::Isolated,
    }))
}

/// No `..`, which could escape the profile.
fn absolute(var: &'static str, value: &OsStr) -> Result<PathBuf> {
    if value.is_empty() {
        return Err(Error::BadOverride {
            var,
            reason: "is empty",
        });
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(Error::BadOverride {
            var,
            reason: "is not an absolute path",
        });
    }
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(Error::BadOverride {
            var,
            reason: "contains a `..` component",
        });
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn absolute_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    fn os() -> OsDirs {
        OsDirs {
            home: Some(absolute_path("user")),
            data_local: Some(absolute_path("user-data")),
        }
    }

    fn overrides(home: Option<&Path>, data: Option<&Path>) -> Overrides {
        Overrides {
            home: home.map(|path| path.as_os_str().to_owned()),
            data: data.map(|path| path.as_os_str().to_owned()),
        }
    }

    #[test]
    fn release_builds_ignore_the_test_profile_variables() {
        let profile = absolute_path("profile");
        let profile_data = absolute_path("profile-data");
        let ignored = [
            overrides(Some(profile.as_path()), Some(profile_data.as_path())),
            overrides(Some(Path::new("relative")), Some(Path::new(""))),
            overrides(None, Some(profile_data.as_path())),
            overrides(Some(Path::new("")), None),
        ];
        for env in ignored {
            let paths = resolve(&env, BuildKind::Release, &os()).unwrap();
            assert_eq!(
                paths,
                Paths {
                    home: absolute_path("user"),
                    data: absolute_path("user-data").join(DATA_DIR_NAME),
                    profile: Profile::Standard,
                },
                "release with {env:?}"
            );
        }
    }

    #[test]
    fn debug_builds_honour_the_test_profile() {
        let plain = resolve(&Overrides::default(), BuildKind::Debug, &os()).unwrap();
        assert_eq!(
            plain,
            Paths {
                home: absolute_path("user"),
                data: absolute_path("user-data").join(DEBUG_DATA_DIR_NAME),
                profile: Profile::Standard,
            }
        );

        // An isolated profile needs no OS folders.
        let no_os = OsDirs::default();
        let home = absolute_path("profile");
        let home_only = resolve(
            &overrides(Some(home.as_path()), None),
            BuildKind::Debug,
            &no_os,
        )
        .unwrap();
        assert_eq!(
            home_only,
            Paths {
                home: home.clone(),
                data: home.join(DATA_DIR_NAME),
                profile: Profile::Isolated,
            }
        );

        let data = absolute_path("profile-data");
        let both = resolve(
            &overrides(Some(home.as_path()), Some(data.as_path())),
            BuildKind::Debug,
            &no_os,
        )
        .unwrap();
        assert_eq!(
            both,
            Paths {
                home,
                data,
                profile: Profile::Isolated,
            }
        );
    }

    #[test]
    fn debug_builds_fail_closed_on_bad_values() {
        let home = absolute_path("profile");
        let data = absolute_path("profile-data");
        let home_up = home.join("..").join("escape");
        let data_up = data.join("..").join("escape");
        let cases = [
            (overrides(None, Some(data.as_path())), DATA_VAR),
            (overrides(Some(Path::new("relative/home")), None), HOME_VAR),
            (
                overrides(Some(home.as_path()), Some(Path::new("relative/data"))),
                DATA_VAR,
            ),
            (overrides(Some(Path::new("")), None), HOME_VAR),
            (
                overrides(Some(home.as_path()), Some(Path::new(""))),
                DATA_VAR,
            ),
            (overrides(Some(home_up.as_path()), None), HOME_VAR),
            (
                overrides(Some(home.as_path()), Some(data_up.as_path())),
                DATA_VAR,
            ),
        ];
        for (env, bad_var) in cases {
            match resolve(&env, BuildKind::Debug, &os()) {
                Err(Error::BadOverride { var, .. }) => assert_eq!(var, bad_var, "{env:?}"),
                other => panic!("{env:?} should fail on {bad_var}, got {other:?}"),
            }
        }
    }
}
