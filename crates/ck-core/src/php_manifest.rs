//! A PHP build's extensions (D9), from its `ck-runtime.json` with the user's choices applied. Build
//! defects are noted and skipped; a bad user choice refuses the start.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::escape_untrusted;
use crate::layout;
use crate::php_settings::{ExtensionChoices, ExtensionClass, ExtensionInfo};
use crate::service_settings::Invalid;

const FILE: &str = "ck-runtime.json";

const MAX_BYTES: u64 = 64 * 1024;

const MAX_NAME: usize = 32;

/// What the ini loads, and why anything was skipped.
#[derive(Debug, Default)]
pub(crate) struct Extensions {
    /// Sorted; needed modules are built in, so load order is safe.
    pub(crate) load: Vec<Load>,
    pub(crate) notes: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum Load {
    Shared(String),
    /// opcache while shared (PHP 7.4 to 8.4), by absolute path.
    Zend(PathBuf),
}

/// A name in two classes keeps the first.
#[derive(Debug, Default)]
pub(crate) struct Manifest {
    classes: BTreeMap<String, ExtensionClass>,
    notes: Vec<String>,
}

impl Manifest {
    fn class(&self, name: &str) -> Option<ExtensionClass> {
        self.classes.get(name).copied()
    }

    fn named(&self, class: ExtensionClass) -> impl Iterator<Item = &str> {
        self.classes
            .iter()
            .filter(move |(_, c)| **c == class)
            .map(|(name, _)| name.as_str())
    }
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    extensions: Classes,
}

#[derive(Default, Deserialize)]
struct Classes {
    #[serde(default)]
    builtin: Vec<String>,
    #[serde(default)]
    default: Vec<String>,
    #[serde(default)]
    optional: Vec<String>,
}

/// The extensions `root` loads under `choices`; `Err` names the bad field.
pub(crate) fn extensions(root: &Path, choices: &ExtensionChoices) -> Result<Extensions, Invalid> {
    let mut out = Extensions::default();
    let manifest = match read(root) {
        Ok(manifest) => manifest,
        Err(note) => {
            if let Some(name) = choices.enable.first() {
                return Err(Invalid::new(
                    "enable",
                    format!("{name} cannot be turned on: {note}"),
                ));
            }
            out.notes
                .push(format!("no default extension is loaded: {note}"));
            return Ok(out);
        }
    };
    out.notes.extend(manifest.notes.iter().cloned());
    for name in &choices.disable {
        match manifest.class(name) {
            Some(ExtensionClass::Builtin) => {
                return Err(Invalid::new(
                    "disable",
                    format!("{name} is built into PHP and cannot be turned off"),
                ));
            }
            Some(_) => {}
            None => out.notes.push(format!(
                "{name} is turned off but the build does not ship it"
            )),
        }
    }
    for name in &choices.enable {
        match manifest.class(name) {
            Some(ExtensionClass::Builtin) => {
                return Err(Invalid::new(
                    "enable",
                    format!("{name} is built into PHP and always on"),
                ));
            }
            Some(_) => {}
            None => {
                return Err(Invalid::new(
                    "enable",
                    format!("{name} is not an extension of this build"),
                ));
            }
        }
    }
    let defaults: Vec<&str> = manifest.named(ExtensionClass::Default).collect();
    if defaults.is_empty() {
        out.notes.push(format!("{FILE} lists no default extension"));
    }
    let wanted: BTreeSet<&str> = defaults
        .into_iter()
        .chain(choices.enable.iter().map(String::as_str))
        .filter(|name| !choices.disable.contains(*name))
        .collect();
    let ext = root.join("ext");
    for name in wanted {
        let file = ext.join(format!("{name}.so"));
        if !is_regular_file(&file) {
            if choices.enable.contains(name) {
                return Err(Invalid::new(
                    "enable",
                    format!("{name} cannot be turned on: ext/{name}.so is not installed"),
                ));
            }
            out.notes
                .push(format!("skipped {name}: ext/{name}.so is not installed"));
        } else if name == "opcache" {
            out.load.push(Load::Zend(file));
        } else {
            out.load.push(Load::Shared(name.to_owned()));
        }
    }
    Ok(out)
}

/// [`extensions`], also refusing what a save should not store.
pub(crate) fn check_choices(root: &Path, choices: &ExtensionChoices) -> Result<(), Invalid> {
    extensions(root, choices)?;
    if choices.is_empty() {
        return Ok(());
    }
    let manifest =
        read(root).map_err(|note| Invalid::new("disable", format!("cannot be checked: {note}")))?;
    match choices
        .disable
        .iter()
        .find(|name| manifest.class(name).is_none())
    {
        Some(name) => Err(Invalid::new(
            "disable",
            format!("{name} is not an extension of this build"),
        )),
        None => Ok(()),
    }
}

/// Empty when the manifest cannot be read.
pub(crate) fn list(root: &Path, choices: &ExtensionChoices) -> Vec<ExtensionInfo> {
    let Ok(manifest) = read(root) else {
        return Vec::new();
    };
    manifest
        .classes
        .into_iter()
        .map(|(name, class)| {
            let enabled = match class {
                ExtensionClass::Builtin => true,
                ExtensionClass::Default => !choices.disable.contains(&name),
                ExtensionClass::Optional => choices.enable.contains(&name),
            };
            ExtensionInfo {
                name,
                class,
                enabled,
            }
        })
        .collect()
}

/// Opened without following a link.
fn is_regular_file(path: &Path) -> bool {
    matches!(layout::open_regular_no_follow(path), Ok(Some(_)))
}

fn read(root: &Path) -> Result<Manifest, String> {
    let path = root.join(FILE);
    let (file, _) = layout::open_regular_no_follow(&path)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("the build has no {FILE}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {FILE}: {error}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{FILE} is over {MAX_BYTES} bytes"));
    }
    let file: File = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "{FILE} is not valid: {}",
            escape_untrusted(&error.to_string())
        )
    })?;
    let mut manifest = Manifest::default();
    for (class, names) in [
        (ExtensionClass::Builtin, file.extensions.builtin),
        (ExtensionClass::Default, file.extensions.default),
        (ExtensionClass::Optional, file.extensions.optional),
    ] {
        for name in names {
            if is_extension_name(&name) {
                manifest.classes.entry(name).or_insert(class);
            } else {
                manifest.notes.push(format!(
                    "skipped \"{}\": not an extension name",
                    escape_untrusted(&name)
                ));
            }
        }
    }
    Ok(manifest)
}

/// Safe to write into an ini line and join to `ext/`.
pub(crate) fn is_extension_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
