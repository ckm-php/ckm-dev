//! The default extensions of an installed PHP build (D9), read from the
//! `ck-runtime.json` manifest each build carries at its root
//! (`build/php/relocate.sh` writes it).
//!
//! The config module's `generate` reads this once per PHP line, before it
//! renders, so its renderer stays pure. Nothing here can refuse a start: a missing,
//! unreadable or malformed manifest, a name that is not an extension name
//! and a name with no `ext/<name>.so` are each skipped with a note the
//! supervisor logs.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::escape_untrusted;
use crate::layout;

/// The manifest's file name, at the build's root.
const FILE: &str = "ck-runtime.json";

/// The largest manifest read. A real one is about 3 KiB.
const MAX_BYTES: u64 = 64 * 1024;

/// The longest extension name accepted.
const MAX_NAME: usize = 32;

/// What the line's ini loads, and why anything was skipped.
#[derive(Debug, Default)]
pub(crate) struct Extensions {
    /// Sorted by name, each once: PHP resolves the order among the modules
    /// it loads, and every module a shared extension needs (pdo, mysqlnd)
    /// is built in, so the build's smoke test loads them in this order.
    pub(crate) load: Vec<Load>,
    /// One line per skip, for the supervisor's log.
    pub(crate) notes: Vec<String>,
}

/// How one extension is loaded.
#[derive(Debug)]
pub(crate) enum Load {
    /// `extension=<name>`, found in `extension_dir`.
    Shared(String),
    /// `zend_extension=<path>`: opcache while it is a shared extension
    /// (PHP 7.4 to 8.4), loaded by its absolute path as the smoke test does.
    Zend(PathBuf),
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    extensions: Classes,
}

#[derive(Default, Deserialize)]
struct Classes {
    #[serde(default)]
    default: Vec<String>,
}

/// The default extensions of the build installed in `root` that its `ext/`
/// holds.
pub(crate) fn extensions(root: &Path) -> Extensions {
    let mut out = Extensions::default();
    let names = match read_defaults(&root.join(FILE)) {
        Ok(names) => names,
        Err(note) => {
            out.notes.push(note);
            return out;
        }
    };
    let mut wanted = BTreeSet::new();
    for name in names {
        if is_extension_name(&name) {
            wanted.insert(name);
        } else {
            out.notes.push(format!(
                "skipped \"{}\": not an extension name",
                escape_untrusted(&name)
            ));
        }
    }
    if wanted.is_empty() {
        out.notes.push(format!("{FILE} lists no default extension"));
    }
    let ext = root.join("ext");
    for name in wanted {
        let file = ext.join(format!("{name}.so"));
        // Not through a link: a build's own files are regular files.
        if !std::fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            out.notes
                .push(format!("skipped {name}: ext/{name}.so is not installed"));
        } else if name == "opcache" {
            out.load.push(Load::Zend(file));
        } else {
            out.load.push(Load::Shared(name));
        }
    }
    out
}

/// The manifest's default names, or the note saying why there are none.
fn read_defaults(path: &Path) -> Result<Vec<String>, String> {
    let unusable = |why: String| format!("no default extension is loaded: {why}");
    let (file, _) = layout::open_regular_no_follow(path)
        .map_err(|error| unusable(error.to_string()))?
        .ok_or_else(|| unusable(format!("the build has no {FILE}")))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| unusable(format!("cannot read {FILE}: {error}")))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(unusable(format!("{FILE} is over {MAX_BYTES} bytes")));
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|error| {
        unusable(format!(
            "{FILE} is not valid: {}",
            escape_untrusted(&error.to_string())
        ))
    })?;
    Ok(manifest.extensions.default)
}

/// `[a-z0-9_]{1,32}`: a name that is safe to write into an ini line and to
/// join to `ext/`.
fn is_extension_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
