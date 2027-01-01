//! Terminal commands by their own names (Linux, D47): `php`, `composer`,
//! the MySQL clients, `valkey-cli`, `redis-cli`, and `node`, `npm`, `npx`
//! and `corepack` in every terminal.
//!
//! - **Two layers.** Generated POSIX `sh` scripts in `<data>/launchers/bin`
//!   ([`refresh`]) exec the runtime's own binary with their data embedded;
//!   they never call a program of ours. A fixed stub per tool in
//!   `<home>/.local/bin` ([`reconcile`]) runs that script when it is
//!   executable, otherwise the next real tool on PATH after ours,
//!   otherwise exits 127. So `~/.local/bin` changes only when a runtime comes or goes, and
//!   a purged data folder falls through to the system tool.
//! - **`php` and `composer`** pick the PHP line as D11 orders it: the
//!   nearest `.php-version` walking up from `pwd -P` (a regular file, not
//!   a link, owned by the user or root), else the deepest site whose
//!   canonical folder holds the folder, else the newest installed line. A
//!   line that is not installed, or whose ini was never written, is an
//!   error naming the fix, never another PHP. Both set `PHPRC` to the
//!   line's ini, so a PHP started from `PHP_BINARY` (Composer's `@php`
//!   scripts) keeps it. `composer self-update` is refused (D38): it would
//!   overwrite the verified `composer.phar`.
//! - **`node`, `npm`, `npx` and `corepack`** pick the Node major in this
//!   order: the nearest `.nvmrc` or `.node-version` walking up from
//!   `pwd -P` (`.nvmrc` first in one folder; the same owner rule as
//!   `.php-version`), read as `22`, `v22.24.0`, `lts/jod` or `lts/*`,
//!   `node`, `stable` and `latest` (the newest installed major); else the
//!   deepest site that holds the folder, when it has a Node choice; else
//!   the first program of the same name on PATH after the first entry of
//!   ours (the machine's own Node, run untouched; one before ours called
//!   us, so handing back would loop), else the newest installed major
//!   that has the command (for `corepack`, the newest that ships it).
//!   A major asked for that is not installed is an error naming the fix,
//!   never another Node. Our Node runs with its `bin` and the major's npm
//!   global folder `<data>/node/<major>/bin` first on PATH, and with
//!   `NPM_CONFIG_GLOBALCONFIG` naming `<data>/node/<major>/etc/npmrc`
//!   (whose `prefix` is that folder) unless the user set a prefix or a
//!   global config file; a `prefix` in `~/.npmrc` still wins, as npm reads
//!   it after the global file. `corepack` is written only while an
//!   installed major ships it (Node 26 does not).
//! - **Our defaults apply only when the user targets nothing.** The MySQL
//!   clients read `<data>/launchers/mysql-client.cnf` first
//!   (`--defaults-extra-file`: our socket, and `root` for each tool), so
//!   `~/.my.cnf` and the user's own options still win. Nothing is added
//!   when an argument names the option files or a login path, or a host,
//!   port, socket, protocol or DNS SRV name (read as MySQL reads options:
//!   whole long names, bundled short ones), or when `MYSQL_HOST`,
//!   `MYSQL_TCP_PORT` or `MYSQL_UNIX_PORT` is set. `valkey-cli` and
//!   `redis-cli` add `-p 16379` only when no `-h`, `-p`, `-s` or `-u` comes
//!   before the command. The PostgreSQL clients get our socket folder (or
//!   `127.0.0.1`) and port as leading `--host=` and `--port=`, unless an
//!   argument or variable targets a server, and a leading
//!   `--username=postgres` unless one also names a user.
//! - **The generated `sh`** runs its helper programs (`tr`, `ls`, `awk`,
//!   `id`, `dd`, `sed`) with `PATH=/usr/bin:/bin`, and names its own
//!   variables `_l_*`, so neither the caller's PATH nor an exported
//!   variable of the same name changes what it decides or passes on.
//! - **Ours only:** a stub starts with `#!/bin/sh` and the marker line;
//!   only a regular file whose first two lines are exactly these (or the
//!   older versions' shim lines) is rewritten or removed. Anything else at
//!   the path is left byte for byte and reported as
//!   [`ToolState::Foreign`]. Just before a rewrite or removal the file must
//!   still be the one inspected (same device and inode); new files are
//!   hard-linked into place. A linked `~/.local` or `~/.local/bin` is
//!   refused, and a debug build in the standard profile never writes
//!   there.
//! - **The switch** is `Settings::terminal_commands` (on by default).
//!   Profiles and PATH are never edited.
//! - **Open terminal** runs `/bin/sh <data>/launchers/enter <folder>`
//!   ([`enter_script`]): the user's shell (`/bin/sh` when `$SHELL` is not
//!   an absolute executable) in the folder with the launcher folder first
//!   on PATH; refused, naming the folder, when its path holds a `:`, which
//!   PATH cannot carry.
//! - **macOS and Windows:** not supported yet (D26); [`refresh`] does
//!   nothing there, so the callers that run on every OS never fail on it.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;
use crate::paths::Paths;

/// Every command a launcher is written for, with the runtime it runs, in
/// the order they are reported.
pub const TOOLS: [(&str, &str); 26] = [
    ("php", "php"),
    ("composer", "composer"),
    ("mysql", "mysql"),
    ("mysqldump", "mysql"),
    ("mysqladmin", "mysql"),
    ("mysqlcheck", "mysql"),
    ("mysqlimport", "mysql"),
    ("mysqlshow", "mysql"),
    ("mysqlslap", "mysql"),
    ("mysqlbinlog", "mysql"),
    ("mysql_config_editor", "mysql"),
    ("valkey-cli", "valkey"),
    ("redis-cli", "valkey"),
    ("node", "node"),
    ("npm", "node"),
    ("npx", "node"),
    ("corepack", "node"),
    ("psql", "postgresql"),
    ("pg_dump", "postgresql"),
    ("pg_dumpall", "postgresql"),
    ("pg_restore", "postgresql"),
    ("createdb", "postgresql"),
    ("dropdb", "postgresql"),
    ("createuser", "postgresql"),
    ("dropuser", "postgresql"),
    ("pg_isready", "postgresql"),
];

/// Another Node version manager whose folder is in the home folder: its
/// `node` comes first in a terminal where its own setup put it on PATH.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeManager {
    Nvm,
    Fnm,
    Volta,
    Asdf,
}

/// The other Node version managers found in the user's home folder, by
/// their folders' existence alone: `~/.nvm`, `~/.local/share/fnm` or
/// `~/.fnm`, `~/.volta` and `~/.asdf`. Nothing in them is read, run or
/// changed.
pub fn node_managers(paths: &Paths) -> Vec<NodeManager> {
    let home = &paths.home;
    let found = |dirs: &[&[&str]]| {
        dirs.iter().any(|parts| {
            parts
                .iter()
                .fold(home.clone(), |path, part| path.join(part))
                .exists()
        })
    };
    [
        (NodeManager::Nvm, &[&[".nvm"][..]][..]),
        (
            NodeManager::Fnm,
            &[&[".local", "share", "fnm"][..], &[".fnm"]],
        ),
        (NodeManager::Volta, &[&[".volta"]]),
        (NodeManager::Asdf, &[&[".asdf"]]),
    ]
    .into_iter()
    .filter(|(_, dirs)| found(dirs))
    .map(|(manager, _)| manager)
    .collect()
}

/// What is at a tool's path in `~/.local/bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    /// Its runtime is installed and nothing is there yet.
    Missing,
    Ours,
    /// A file, link or folder that is not ours, while its runtime is
    /// installed.
    Foreign,
    /// Its runtime is not installed, so no stub is wanted.
    NotInstalled,
}

/// One tool's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tool {
    pub tool: &'static str,
    pub state: ToolState,
}

/// Another program that comes before our stub on PATH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FirstOnPath {
    pub tool: &'static str,
    /// The PATH entry joined with the tool, as found, not resolved.
    pub path: PathBuf,
}

/// What keeps the commands out of `~/.local/bin` altogether.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// `~/.local` or `~/.local/bin` is a symbolic link, which nothing is
    /// ever written through.
    BinDirLinked,
}

/// The terminal commands, as the Settings page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// The stored switch.
    pub enabled: bool,
    /// Whether this process's PATH lists `<home>/.local/bin`.
    pub dir_on_path: bool,
    /// For each tool whose stub is ours, the first executable of that name
    /// on PATH when it is another program. Empty while the switch is off or
    /// the folder is not on PATH.
    pub first_on_path: Vec<FirstOnPath>,
    /// One entry per [`TOOLS`] item, in that order.
    pub tools: Vec<Tool>,
    /// What keeps every command out of `~/.local/bin`, whatever the switch.
    pub problem: Option<Problem>,
}

/// The terminal commands' state. Odd entries read as
/// [`ToolState::Foreign`], never as an error.
pub fn status(paths: &Paths) -> Result<Status> {
    imp::status(paths)
}

/// Stores the switch, then [`reconcile`]s. Refused, before anything is
/// stored, in a debug build's standard profile.
pub fn set_enabled(paths: &Paths, enabled: bool) -> Result<Status> {
    imp::set_enabled(paths, enabled)
}

/// [`refresh`], removes the older `<data>/shims` folder, then brings
/// `~/.local/bin` in line with the switch: on, a stub for each installed
/// runtime's tools and ours removed for the rest; off, ours removed. A
/// debug build's standard profile skips the `~/.local/bin` step.
pub fn reconcile(paths: &Paths) -> Result<Status> {
    imp::reconcile(paths)
}

/// `<data>/launchers/bin`, the generated scripts by the commands' own
/// names: what a terminal and a site's start-up command put first on PATH.
/// On every OS; only Linux writes it.
pub fn commands_dir(paths: &Paths) -> PathBuf {
    paths.launchers_dir().join("bin")
}

/// Rewrites the scripts in `<data>/launchers` from the installed runtimes
/// and the site list. Nothing when the data folder does not exist yet.
pub fn refresh(paths: &Paths) -> Result<()> {
    imp::refresh(paths)
}

/// Rewrites the scripts and returns `<data>/launchers/enter`, which Open
/// terminal runs with `/bin/sh` and the folder as its one argument.
pub fn enter_script(paths: &Paths) -> Result<PathBuf> {
    imp::enter_script(paths)
}

/// After a Node major's patch update from the version folder `old` to
/// `new`: each link in the major's npm global `bin` that points into `old`
/// (corepack's `yarn` and `pnpm`) is pointed at the same file in `new`, or
/// removed when `new` has no such file. Every other entry stays. Call it
/// while `old` is still on disk.
pub(crate) fn repoint_node_links(paths: &Paths, major: &str, old: &Path, new: &Path) -> Result<()> {
    imp::repoint_node_links(paths, major, old, new)
}

/// "Remove CK Dev from this computer": removes our stubs from
/// `<home>/.local/bin` (not in a debug build's standard profile), and
/// always `<data>/launchers` and the older `<data>/shims`. Returns
/// whether anything was removed.
pub fn remove_all(paths: &Paths) -> Result<bool> {
    imp::remove_all(paths)
}

/// The `tool` launcher of the PostgreSQL client at `program` for the
/// server of `paths` on `port`, as [`refresh`] writes it for the fixed
/// port: the contract test runs the real client this way against a server
/// on a free port.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn postgresql_script(
    paths: &Paths,
    tool: &str,
    program: &std::path::Path,
    port: u16,
) -> Result<String> {
    imp::postgresql_script(tool, program, &imp::postgresql_host(paths, port)?, port)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::fs::{self, DirBuilder, OpenOptions, Permissions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{FirstOnPath, Problem, Status, TOOLS, Tool, ToolState};
    use crate::branding::DISPLAY_NAME;
    use crate::config;
    use crate::error::{Error, Result};
    use crate::install;
    use crate::layout;
    use crate::paths::{BuildKind, Paths, Profile};
    use crate::ports;
    use crate::runtime;
    use crate::settings;
    use crate::site;
    use crate::supervisor::registry;

    /// A stub larger than this is not one we wrote.
    const MAX_STUB_BYTES: u64 = 16 * 1024;

    /// Every launcher is executable by everyone, like any program in a bin
    /// folder; it holds no secret.
    const EXEC_MODE: u32 = 0o755;

    /// The MySQL option file is data, read by the user's own clients.
    const DATA_MODE: u32 = 0o600;

    /// The PATH the generated scripts run their helper programs with.
    const HELPER_PATH: &str = "/usr/bin:/bin";

    /// The mode of a `~/.local` this module creates.
    const LOCAL_MODE: u32 = 0o700;

    /// `<data>/launchers/bin`, the generated scripts.
    const ENTER: &str = "enter";
    const MYSQL_CNF: &str = "mysql-client.cnf";

    /// Each Node command's script inside a Node version folder, run by that
    /// version's `bin/node`; `node` itself has none.
    pub(super) fn node_main(tool: &str) -> Option<&'static str> {
        match tool {
            "npm" => Some("lib/node_modules/npm/bin/npm-cli.js"),
            "npx" => Some("lib/node_modules/npm/bin/npx-cli.js"),
            "corepack" => Some("lib/node_modules/corepack/dist/corepack.js"),
            _ => None,
        }
    }

    /// The LTS codenames a version file may name as `lts/<codename>`, with
    /// their majors (the `lts` field of nodejs.org's release index).
    const NODE_CODENAMES: [(&str, &str); 6] = [
        ("gallium", "16"),
        ("hydrogen", "18"),
        ("iron", "20"),
        ("jod", "22"),
        ("krypton", "24"),
        ("lithium", "26"),
    ];

    /// Older versions' session folder under the data folder.
    const LEGACY_SESSION_DIR: &str = "shims";

    const SHEBANG: &str = "#!/bin/sh";

    /// The second line of every launcher, and how one is told from any
    /// other file (here and in the stubs' own PATH walk). An opaque id with
    /// no product name, so a rename keeps recognising the stubs it wrote.
    pub(super) const MARKER: &str =
        "# launcher 5e0c7a91d2b4 (generated: rewritten or removed automatically)";

    /// Older versions' shims' second line. Frozen as a literal, never built
    /// from the branding, so those shims stay ours after a rename.
    pub(super) const LEGACY_MARKER: &str = "# CK Dev shim (ck shims off removes it)";

    /// The variable a stub or Node script sets to `<tool>:<pid>:<hops>` just
    /// before it hands over to another program on PATH. Seen again with the
    /// same tool and pid, another manager's shim has `exec`ed back to ours,
    /// so the walk is skipped instead of looping. A child process has
    /// another pid, and another tool in the same process (the machine's
    /// `npm` running `env node`) another name, so both hand over as usual;
    /// `<hops>` counts the hand-overs of one tool in a row, and after eight
    /// (the `[0-7]` in both scripts) the walk is skipped too, which ends a
    /// shim after ours that starts its target as a child. Opaque, like
    /// [`MARKER`].
    const HANDOVER_GUARD: &str = "_l_5e0c7a91d2b4";

    /// The words Composer would read as `self-update`: unambiguous
    /// prefixes of three letters or more, in any case.
    const REFUSED_COMMANDS: [&str; 2] = ["self-update", "selfupdate"];

    pub(super) fn bin_dir(home: &Path) -> PathBuf {
        home.join(".local").join("bin")
    }

    fn scripts_dir(paths: &Paths) -> PathBuf {
        super::commands_dir(paths)
    }

    pub(super) fn status(paths: &Paths) -> Result<Status> {
        let enabled = settings::load(paths)?.terminal_commands;
        status_with(paths, enabled, std::env::var_os("PATH").as_deref())
    }

    /// [`status`] for a given switch and PATH. A tool counts as installed
    /// while its generated script exists.
    pub(super) fn status_with(
        paths: &Paths,
        enabled: bool,
        path: Option<&OsStr>,
    ) -> Result<Status> {
        let dir = bin_dir(&paths.home);
        let on_path = dir_on_path(path, &dir);
        let scripts = existing_scripts(paths);
        let mut tools = Vec::new();
        let mut first = Vec::new();
        for (tool, _) in TOOLS {
            let installed = scripts.contains(tool);
            let state = match find(&dir.join(tool))? {
                Found::Ours(_) => ToolState::Ours,
                _ if !installed => ToolState::NotInstalled,
                Found::Missing => ToolState::Missing,
                Found::Foreign => ToolState::Foreign,
            };
            if enabled
                && on_path
                && state == ToolState::Ours
                && let Some(found) = first_on_path(path, tool)
                && !matches!(find(&found), Ok(Found::Ours(_)))
            {
                first.push(FirstOnPath { tool, path: found });
            }
            tools.push(Tool { tool, state });
        }
        Ok(Status {
            enabled,
            dir_on_path: on_path,
            first_on_path: first,
            tools,
            problem: linked_bin_dir(&paths.home).then_some(Problem::BinDirLinked),
        })
    }

    pub(super) fn set_enabled(paths: &Paths, enabled: bool) -> Result<Status> {
        may_change(BuildKind::current(), paths.profile)?;
        settings::update(paths, |stored| stored.terminal_commands = enabled)?;
        reconcile_in(BuildKind::current(), paths)
    }

    pub(super) fn reconcile(paths: &Paths) -> Result<Status> {
        reconcile_in(BuildKind::current(), paths)
    }

    /// [`reconcile`] for the given build. Off removes our stubs before
    /// anything else, so a later failure never leaves them live; every step
    /// is tried and the first error is returned after them all.
    pub(super) fn reconcile_in(build: BuildKind, paths: &Paths) -> Result<Status> {
        let enabled = settings::load(paths)?.terminal_commands;
        let stubs_allowed = may_change(build, paths.profile).is_ok();
        let removed = if !enabled && stubs_allowed {
            remove_stubs_unless_linked(&paths.home).map(drop)
        } else {
            Ok(())
        };
        let written = write_scripts(paths);
        let legacy = remove_tree(&paths.data.join(LEGACY_SESSION_DIR)).map(drop);
        let stubs = if enabled && stubs_allowed {
            // After a failed write, the scripts that are there.
            let wanted = match &written {
                Ok(written) => written.clone(),
                Err(_) => existing_scripts(paths),
            };
            write_stubs(&paths.home, &scripts_dir(paths), &wanted)
        } else {
            Ok(())
        };
        removed?;
        written?;
        legacy?;
        stubs?;
        status_with(paths, enabled, std::env::var_os("PATH").as_deref())
    }

    /// The tools whose generated script is a regular file now.
    fn existing_scripts(paths: &Paths) -> BTreeSet<&'static str> {
        let scripts = scripts_dir(paths);
        TOOLS
            .iter()
            .map(|(tool, _)| *tool)
            .filter(|tool| {
                fs::symlink_metadata(scripts.join(tool)).is_ok_and(|meta| meta.is_file())
            })
            .collect()
    }

    pub(super) fn refresh(paths: &Paths) -> Result<()> {
        write_scripts(paths).map(drop)
    }

    /// The script refuses a launcher folder with a `:` too; refused here
    /// first, so the window shows why rather than a terminal that closes.
    pub(super) fn enter_script(paths: &Paths) -> Result<PathBuf> {
        layout::ensure(paths)?;
        write_scripts(paths)?;
        if let Some(message) = path_split_message(&scripts_dir(paths))? {
            return Err(Error::Internal(message));
        }
        Ok(paths.launchers_dir().join(ENTER))
    }

    pub(super) fn remove_all(paths: &Paths) -> Result<bool> {
        remove_all_in(BuildKind::current(), paths)
    }

    /// [`remove_all`] for the given build. A build that may not change
    /// `~/.local/bin` skips that step and still removes the data-folder
    /// scripts, its own.
    pub(super) fn remove_all_in(build: BuildKind, paths: &Paths) -> Result<bool> {
        let stubs = if may_change(build, paths.profile).is_err() {
            Ok(false)
        } else {
            remove_stubs_unless_linked(&paths.home).map(|removed| removed > 0)
        };
        // The data-folder scripts go even when the first step failed.
        let scripts = remove_tree(&paths.launchers_dir());
        let legacy = remove_tree(&paths.data.join(LEGACY_SESSION_DIR));
        let (stubs, scripts, legacy) = (stubs?, scripts?, legacy?);
        Ok(stubs || scripts || legacy)
    }

    /// A debug build in the standard profile never touches the real
    /// `~/.local/bin`; a test profile and a release build may.
    pub(super) fn may_change(build: BuildKind, profile: Profile) -> Result<()> {
        if build == BuildKind::Debug && profile == Profile::Standard {
            return Err(Error::Internal(
                "a development build does not change the terminal commands; \
                 use a test profile (CK_DEV_HOME) or the installed app"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    // ---- The generated scripts -------------------------------------------

    /// Writes every launcher the installed runtimes call for into
    /// `<data>/launchers/bin`, removes the ones whose runtime is gone, and
    /// writes the MySQL option file and the enter script. Returns the tools
    /// written. Nothing when the data folder does not exist.
    pub(super) fn write_scripts(paths: &Paths) -> Result<BTreeSet<&'static str>> {
        if !fs::symlink_metadata(&paths.data).is_ok_and(|meta| meta.is_dir()) {
            return Ok(BTreeSet::new());
        }
        let installed = install::installed(paths)?;
        let sites = site::load(paths)?;
        let php = config::php_lines(paths, &installed)?;
        let composer = registry::newest(&installed, "composer")
            .map(|composer| paths.runtime_dir(&composer.name, &composer.version));
        let mysql = registry::selected(paths, &installed, "mysql")?
            .map(|mysql| paths.runtime_dir(&mysql.name, &mysql.version));
        let valkey = registry::selected(paths, &installed, "valkey")?
            .map(|valkey| paths.runtime_dir(&valkey.name, &valkey.version));
        let postgresql = registry::selected(paths, &installed, "postgresql")?
            .map(|postgresql| paths.runtime_dir(&postgresql.name, &postgresql.version));
        let node: Vec<NodeTarget> = runtime::newest_by_line(&installed, "node")
            .into_iter()
            .filter_map(|(major, runtime)| {
                let root = paths.runtime_dir(&runtime.name, &runtime.version);
                is_program(&root.join("bin").join("node")).then(|| NodeTarget {
                    prefix: paths.node_prefix_dir(&major),
                    major,
                    root,
                })
            })
            .collect();

        let dir = paths.launchers_dir();
        layout::ensure_private_dir(&dir)?;
        let scripts = scripts_dir(paths);
        layout::ensure_private_dir(&scripts)?;
        let cnf = dir.join(MYSQL_CNF);

        let lines: Vec<PhpTarget> = php
            .iter()
            .map(|line| PhpTarget {
                line: line.line.clone(),
                program: config::php_program(&line.root),
                ini: config::php_ini_path(paths, &line.line),
            })
            .collect();
        let table = site_table(&sites);
        let resolver = Resolver {
            lines: &lines,
            sites: &table,
            helper_path: HELPER_PATH,
        };
        let node_resolver = NodeResolver {
            majors: &node,
            sites: &table,
            helper_path: HELPER_PATH,
            own_dir: &scripts,
        };

        // The option file first, so no script names one that is not there;
        // the npm global folders too. A global folder that cannot be made
        // leaves its major on npm's own default, so the scripts are written
        // all the same and the error is returned after them.
        if mysql.is_some() {
            write_private(&cnf, &mysql_cnf(paths)?, DATA_MODE)?;
        }
        let mut prefix_error = None;
        for target in &node {
            if let Err(error) = node_prefix(paths, target) {
                prefix_error.get_or_insert(error);
            }
        }
        let mut written = BTreeSet::new();
        for (tool, runtime) in TOOLS {
            let text = match runtime {
                "php" if !lines.is_empty() => Some(resolver.php()?),
                "composer" => match &composer {
                    Some(root) => Some(resolver.composer(&root.join("bin").join("composer.phar"))?),
                    None => None,
                },
                "mysql" => match &mysql {
                    Some(root) if is_program(&root.join("bin").join(tool)) => {
                        Some(mysql_script(tool, &root.join("bin").join(tool), &cnf)?)
                    }
                    _ => None,
                },
                "valkey" => match &valkey {
                    Some(root) if is_program(&root.join("bin").join("valkey-cli")) => {
                        Some(valkey_script(tool, &root.join("bin").join("valkey-cli"))?)
                    }
                    _ => None,
                },
                "node" if node_resolver.serves(tool) => Some(node_resolver.script(tool)?),
                "postgresql" => match &postgresql {
                    Some(root) if is_program(&root.join("bin").join(tool)) => {
                        Some(postgresql_script(
                            tool,
                            &root.join("bin").join(tool),
                            &postgresql_host(paths, ports::POSTGRESQL)?,
                            ports::POSTGRESQL,
                        )?)
                    }
                    _ => None,
                },
                _ => None,
            };
            let file = scripts.join(tool);
            match text {
                Some(text) => {
                    write_private(&file, &text, EXEC_MODE)?;
                    written.insert(tool);
                }
                None => remove_file(&file)?,
            }
        }
        // Gone only after the scripts that named it.
        if mysql.is_none() {
            remove_file(&cnf)?;
        }
        write_private(&dir.join(ENTER), &enter_text(&scripts)?, EXEC_MODE)?;
        match prefix_error {
            Some(error) => Err(error),
            None => Ok(written),
        }
    }

    /// Makes one major's npm global folder, `<data>/node/<major>` with
    /// `bin`, `lib` and `etc`, and writes `etc/npmrc` naming it as npm's
    /// `prefix`, keeping the user's own settings in it (`npm config set -g`
    /// writes there). What is there is kept: npm installs into it. A path
    /// npm would read differently (a `$`, which npm expands) gets no
    /// `prefix`, so that major keeps npm's own default. A file that is not
    /// UTF-8, or a link, is not ours to rewrite, and is left.
    fn node_prefix(paths: &Paths, target: &NodeTarget) -> Result<()> {
        layout::ensure_private_dir(&paths.node_dir())?;
        layout::ensure_private_dir(&target.prefix)?;
        for sub in ["bin", "lib", "etc"] {
            let dir = target.prefix.join(sub);
            layout::create_private_dir(&dir)?;
            if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
                return Err(Error::Internal(format!(
                    "{} is not a folder, so npm's global folder for Node {} is not set",
                    dir.display(),
                    target.major
                )));
            }
        }
        let npmrc = target.prefix.join("etc").join("npmrc");
        let existing = match fs::symlink_metadata(&npmrc) {
            Ok(meta) if meta.is_symlink() => return Ok(()),
            Ok(meta) if meta.is_file() => {
                match String::from_utf8(fs::read(&npmrc).map_err(|e| Error::io("read", &npmrc, e))?)
                {
                    Ok(text) => text,
                    Err(_) => return Ok(()),
                }
            }
            _ => String::new(),
        };
        match npmrc_text(&target.prefix, &target.major, &existing) {
            Some(text) => write_private(&npmrc, &text, DATA_MODE),
            None => remove_file(&npmrc),
        }
    }

    /// The second line of the header [`npmrc_text`] writes.
    const NPMRC_TAIL: &str =
        "; its updates. A prefix in your ~/.npmrc or npm_config_prefix still wins.";

    /// The global npmrc of one major: our header and `prefix` as a JSON
    /// string, which npm's `ini` reads back exactly, so a space, `;` or `#`
    /// in the path stays; then every line of `existing` (the file as it is)
    /// but our header and its top-level `prefix`, as they are. No `prefix`
    /// for a path that is not plain UTF-8 or holds a `$` (npm expands
    /// `${NAME}` in every value): only the user's lines then, and `None`,
    /// no file, when there are none.
    pub(super) fn npmrc_text(prefix: &Path, major: &str, existing: &str) -> Option<String> {
        let head = format!("; Generated by {DISPLAY_NAME}: npm's global folder for Node ");
        let mut section = false;
        let mut kept = String::new();
        for line in existing.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = true;
            }
            let ours =
                line.starts_with(&head) || line == NPMRC_TAIL || (!section && is_npm_prefix(line));
            if !ours {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        let quoted = plain_text(prefix)
            .ok()
            .filter(|text| !text.contains('$'))
            .and_then(|text| serde_json::to_string(text).ok());
        match quoted {
            Some(quoted) => Some(format!(
                "{head}{major}, kept across\n{NPMRC_TAIL}\n\
                 prefix={quoted}\n{kept}"
            )),
            None if kept.trim().is_empty() => None,
            None => Some(kept),
        }
    }

    /// Whether npm's `ini` reads `line` as the key `prefix`: the text before
    /// the first `=`, trimmed, unquoted, or else cut at a `;` or `#`, with
    /// an array's `[]` taken off. Comments are no key.
    fn is_npm_prefix(line: &str) -> bool {
        let trimmed = line.trim_start();
        if trimmed.starts_with([';', '#']) {
            return false;
        }
        let key = line.split('=').next().unwrap_or("").trim();
        let quoted = key.len() >= 2
            && ((key.starts_with('"') && key.ends_with('"'))
                || (key.starts_with('\'') && key.ends_with('\'')));
        let key = if quoted {
            &key[1..key.len() - 1]
        } else {
            key.split([';', '#']).next().unwrap_or("").trim()
        };
        key.strip_suffix("[]").unwrap_or(key) == "prefix"
    }

    pub(super) fn repoint_node_links(
        paths: &Paths,
        major: &str,
        old: &Path,
        new: &Path,
    ) -> Result<()> {
        let (Some(new_name), true) = (new.file_name(), old.parent() == new.parent()) else {
            return Err(Error::Internal(format!(
                "{} and {} are not two versions of one runtime",
                old.display(),
                new.display()
            )));
        };
        let bin = paths.node_prefix_dir(major).join("bin");
        if !fs::symlink_metadata(&bin).is_ok_and(|meta| meta.is_dir()) {
            return Ok(());
        }
        // corepack writes each link relative to the real path of the folder,
        // so the data folder may be reached through a link of the user's.
        let bases: Vec<PathBuf> = [Some(bin.clone()), fs::canonicalize(&bin).ok()]
            .into_iter()
            .flatten()
            .collect();
        let roots: Vec<PathBuf> = [Some(old.to_path_buf()), fs::canonicalize(old).ok()]
            .into_iter()
            .flatten()
            .collect();
        let entries = fs::read_dir(&bin).map_err(|e| Error::io("read", &bin, e))?;
        for entry in entries {
            let link = entry.map_err(|e| Error::io("read", &bin, e))?.path();
            if !fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink()) {
                continue;
            }
            let target = fs::read_link(&link).map_err(|e| Error::io("read", &link, e))?;
            let Some(moved) = bases
                .iter()
                .find_map(|base| swap_version(base, &target, &roots, new_name))
            else {
                continue;
            };
            if fs::metadata(bin.join(&moved)).is_ok() {
                replace_link(&link, &moved)?;
            } else {
                remove_file(&link)?;
            }
        }
        Ok(())
    }

    /// `target` (a link in `base`) with the folder it reaches that is one of
    /// `roots` renamed to `new_name`, in the same form, relative or
    /// absolute; `None` when it does not end inside one of `roots`. Read
    /// lexically: `base` is the link's folder, so `..` leaves it.
    fn swap_version(
        base: &Path,
        target: &Path,
        roots: &[PathBuf],
        new_name: &OsStr,
    ) -> Option<PathBuf> {
        use std::path::Component;

        let mut at = if target.is_absolute() {
            PathBuf::new()
        } else {
            base.to_path_buf()
        };
        let mut out = PathBuf::new();
        let mut inside: Option<PathBuf> = None;
        for component in target.components() {
            match component {
                Component::ParentDir => {
                    at.pop();
                }
                Component::Normal(name) => {
                    at.push(name);
                    if inside.is_none() && roots.contains(&at) {
                        at.set_file_name(new_name);
                        inside = Some(at.clone());
                        out.push(new_name);
                        continue;
                    }
                }
                Component::CurDir | Component::RootDir | Component::Prefix(_) => {
                    at.push(component);
                }
            }
            out.push(component);
        }
        let root = inside?;
        (at.starts_with(&root) && at != root).then_some(out)
    }

    /// Points the link `link` at `target`, by a new link renamed over it.
    fn replace_link(link: &Path, target: &Path) -> Result<()> {
        let mut temp = link.as_os_str().to_owned();
        temp.push(format!(".{}.tmp", std::process::id()));
        let temp = PathBuf::from(temp);
        let _ = fs::remove_file(&temp);
        std::os::unix::fs::symlink(target, &temp).map_err(|e| Error::io("create", &temp, e))?;
        fs::rename(&temp, link).map_err(|e| {
            let _ = fs::remove_file(&temp);
            Error::io("replace", link, e)
        })
    }

    fn is_program(path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
    }

    /// One installed PHP line, as the scripts run it.
    pub(super) struct PhpTarget {
        pub(super) line: String,
        pub(super) program: PathBuf,
        pub(super) ini: PathBuf,
    }

    /// One site of the table: its canonical folder without a trailing `/`
    /// (`""` for `/`), its line, its slug and its Node major (`""` when it
    /// has no Node choice).
    pub(super) struct SiteRow {
        pub(super) root: String,
        pub(super) line: String,
        pub(super) slug: String,
        pub(super) node: String,
    }

    /// The sites whose folder resolves to a path a script can quote. One
    /// that cannot be resolved or quoted is left out: it has no folder for
    /// `pwd -P` to be inside.
    fn site_table(sites: &[site::Site]) -> Vec<SiteRow> {
        sites
            .iter()
            .filter_map(|site| {
                let root = fs::canonicalize(&site.root).ok()?;
                let text = root.to_str()?;
                if text.chars().any(char::is_control) {
                    return None;
                }
                Some(SiteRow {
                    root: text.trim_end_matches('/').to_owned(),
                    line: site.php_line.clone(),
                    slug: site.slug.clone(),
                    node: site.node.clone().unwrap_or_default(),
                })
            })
            .collect()
    }

    /// The data the `php` and `composer` scripts embed.
    pub(super) struct Resolver<'a> {
        pub(super) lines: &'a [PhpTarget],
        pub(super) sites: &'a [SiteRow],
        /// The PATH their helper programs run with ([`HELPER_PATH`]).
        pub(super) helper_path: &'a str,
    }

    impl Resolver<'_> {
        pub(super) fn php(&self) -> Result<String> {
            Ok(format!("{}{RESOLVE}{PHP_TAIL}", self.header("php", "PHP")?))
        }

        pub(super) fn composer(&self, phar: &Path) -> Result<String> {
            let mut text = self.header("composer", "Composer")?;
            text.push_str(&format!("_l_phar={}\n", sh_path(phar)?));
            text.push_str(&refused_function());
            text.push_str(COMPOSER_GUARD);
            text.push_str(RESOLVE);
            text.push_str(COMPOSER_TAIL);
            Ok(text)
        }

        /// The shebang, marker, names, the helper runner and the two
        /// tables.
        fn header(&self, tool: &str, what: &str) -> Result<String> {
            let mut text = format!(
                "{SHEBANG}\n{MARKER}\n\
                 # {what} on the PHP line of the current folder: its .php-version, else\n\
                 # the site that holds it, else the newest line. Rewritten by {DISPLAY_NAME}\n\
                 # whenever runtimes or sites change.\n\
                 set -f\n\
                 _l_tool={}\n\
                 _l_app={}\n\
                 _l_newest={}\n\
                 _l_helpers={}\n{HELPER}",
                sh_str(tool)?,
                sh_str(DISPLAY_NAME)?,
                sh_str(self.lines.last().map_or("", |line| line.line.as_str()))?,
                sh_str(self.helper_path)?,
            );
            text.push_str("_l_php_line() {\n\tcase $1 in\n");
            for line in self.lines {
                text.push_str(&format!(
                    "\t{}) _l_php={}; _l_ini={} ;;\n",
                    sh_str(&line.line)?,
                    sh_path(&line.program)?,
                    sh_path(&line.ini)?
                ));
            }
            text.push_str("\t*) return 1 ;;\n\tesac\n}\n");
            text.push_str("_l_php_site() {\n");
            for row in self.sites {
                text.push_str(&format!(
                    "\t_l_site {} {} {}\n",
                    sh_str(&row.root)?,
                    sh_str(&row.line)?,
                    sh_str(&row.slug)?
                ));
            }
            text.push_str("\t:\n}\n");
            Ok(text)
        }
    }

    /// `_l_run <program> <args>`: a helper program from [`HELPER_PATH`] in
    /// the C locale, in a subshell, so neither the caller's PATH nor a
    /// shell function of the same name decides which program runs.
    const HELPER: &str = r#"_l_run() (
	PATH=$_l_helpers
	LC_ALL=C
	export LC_ALL
	exec "$@"
)
"#;

    /// The line resolution both PHP scripts share. Sets `_l_line`, `_l_php`
    /// and `_l_ini` and exports `PHPRC` as the ini, or stops with an error
    /// naming the fix. `$@` is never touched.
    const RESOLVE: &str = r#"_l_clean() {
	printf '%s' "$1" | _l_run tr -c '[:print:]' '?'
}
_l_fail() {
	printf '%s: %s\n' "$_l_tool" "$1" >&2
	exit 1
}
_l_number() {
	case $1 in
	0) return 0 ;;
	'' | 0* | *[!0-9]*) return 1 ;;
	esac
	[ ${#1} -le 3 ]
}
_l_to_line() {
	_l_major=${1%%.*}
	[ "$_l_major" != "$1" ] || return 1
	_l_rest=${1#*.}
	_l_minor=${_l_rest%%[.-]*}
	_l_tail=${_l_rest#"$_l_minor"}
	_l_number "$_l_major" && _l_number "$_l_minor" || return 1
	case $_l_tail in
	'') ;;
	.*)
		_l_patch=${_l_tail#.}
		_l_patch=${_l_patch%%-*}
		_l_number "$_l_patch" || return 1
		_l_build=${_l_tail#."$_l_patch"}
		case $_l_build in
		'' | -[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9]) ;;
		-ck[1-9]*)
			case ${_l_build#-ck} in *[!0-9]*) return 1 ;; esac
			;;
		*) return 1 ;;
		esac
		;;
	*) return 1 ;;
	esac
	_l_line=$_l_major.$_l_minor
}
_l_owned() {
	[ -f "$1" ] && [ ! -L "$1" ] || return 1
	_l_owner=$(_l_run ls -nd -- "$1" 2>/dev/null | _l_run awk '{ print $3 }')
	[ "$_l_owner" = 0 ] || [ "$_l_owner" = "$(_l_run id -u)" ]
}
_l_line=
_l_from=
_l_cwd=$(pwd -P 2>/dev/null) || _l_cwd=
_l_dir=${_l_cwd%/}
while [ -n "$_l_cwd" ]; do
	_l_file=$_l_dir/.php-version
	if _l_owned "$_l_file"; then
		_l_first=$(_l_run dd if="$_l_file" bs=256 count=1 2>/dev/null | _l_run sed -n '1{s/^[[:space:]]*//;s/[[:space:]]*$//;p;}')
		_l_to_line "$_l_first" || _l_fail "$(_l_clean "$_l_file") does not name a PHP version such as 8.4"
		_l_from=$(_l_clean "$_l_file")
		break
	fi
	[ -n "$_l_dir" ] || break
	_l_dir=${_l_dir%/*}
done
if [ -z "$_l_line" ] && [ -n "$_l_cwd" ]; then
	_l_depth=-1
	_l_site() {
		case $_l_cwd/ in
		"$1"/*)
			if [ ${#1} -gt "$_l_depth" ]; then
				_l_depth=${#1}
				_l_line=$2
				_l_from="the site $3"
			fi
			;;
		esac
	}
	_l_php_site
fi
if [ -z "$_l_line" ]; then
	[ -n "$_l_newest" ] || _l_fail "no PHP line is installed; install one in $_l_app first"
	_l_line=$_l_newest
	_l_from='the newest installed line'
fi
_l_php_line "$_l_line" || _l_fail "PHP $_l_line (from $_l_from) is not installed; install it in $_l_app first"
[ -f "$_l_ini" ] || _l_fail "the settings for PHP $_l_line do not exist yet; start $_l_app once so they are written"
PHPRC=$_l_ini
export PHPRC
"#;

    const PHP_TAIL: &str = r#"exec "$_l_php" -c "$_l_ini" "$@"
"#;

    const COMPOSER_GUARD: &str = r#"if _l_refused "$@"; then
	printf '%s: `composer %s` is not run here: update Composer from %s\n' \
		"$_l_tool" "$(printf '%s' "$_l_word" | _l_run tr -c '[:print:]' '?')" "$_l_app" >&2
	exit 1
fi
"#;

    const COMPOSER_TAIL: &str = r#"[ -f "$_l_phar" ] || _l_fail "Composer has no composer.phar; uninstall it and install it again"
exec "$_l_php" -c "$_l_ini" "$_l_phar" "$@"
"#;

    /// `_l_refused "$@"`: whether Composer would read the arguments as
    /// `self-update`, setting `_l_word` to the word it would run. Composer's
    /// console takes the first argument that is not an option or an
    /// option's value as the command (`-d` and `--working-dir` take the
    /// next argument unless written with `=` or last, and a short set such
    /// as `-vd` ends in one), runs any unambiguous case-insensitive prefix
    /// of a name, and reads the rest after `global` (or a prefix of it) as
    /// a command of its own. A guard against the obvious spellings, not a
    /// boundary: anyone can run the phar with PHP directly.
    pub(super) fn refused_function() -> String {
        let global = prefix_patterns(&["global"], 1);
        let refused = prefix_patterns(&REFUSED_COMMANDS, 3);
        format!(
            r#"_l_refused() {{
	_l_count=$#
	_l_index=0
	_l_value=0
	for _l_arg in "$@"; do
		_l_index=$((_l_index + 1))
		if [ "$_l_value" = 1 ]; then
			_l_value=0
			continue
		fi
		case $_l_arg in
		-*)
			[ "$_l_index" -lt "$_l_count" ] || continue
			case $_l_arg in
			*=*) ;;
			--working-dir) _l_value=1 ;;
			--*) ;;
			-*d) case ${{_l_arg%d}} in *d*) ;; *) _l_value=1 ;; esac ;;
			esac
			continue
			;;
		{global}) continue ;;
		{refused})
			_l_word=$_l_arg
			return 0
			;;
		esac
		return 1
	done
	return 1
}}
"#
        )
    }

    /// Every prefix of each word at least `min` long, each letter matched
    /// in either case, joined for a `case` arm: `[gG]|[gG][lL]|…`.
    pub(super) fn prefix_patterns(words: &[&str], min: usize) -> String {
        let mut seen = BTreeSet::new();
        let mut patterns = Vec::new();
        for word in words {
            for end in min..=word.len() {
                let prefix = &word[..end];
                if !seen.insert(prefix.to_owned()) {
                    continue;
                }
                patterns.push(
                    prefix
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphabetic() {
                                format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase())
                            } else {
                                c.to_string()
                            }
                        })
                        .collect::<String>(),
                );
            }
        }
        patterns.join(" | ")
    }

    /// One installed Node major, as the scripts run it.
    pub(super) struct NodeTarget {
        pub(super) major: String,
        /// The version folder: `bin/node` and the npm and corepack
        /// scripts under `lib/node_modules`.
        pub(super) root: PathBuf,
        /// `<data>/node/<major>`: npm's global folder for the major.
        pub(super) prefix: PathBuf,
    }

    /// The data the Node scripts embed.
    pub(super) struct NodeResolver<'a> {
        /// Ascending by major, so the last is the newest.
        pub(super) majors: &'a [NodeTarget],
        pub(super) sites: &'a [SiteRow],
        /// The PATH their helper programs run with ([`HELPER_PATH`]).
        pub(super) helper_path: &'a str,
        /// `<data>/launchers/bin`, which the PATH walk skips.
        pub(super) own_dir: &'a Path,
    }

    impl NodeResolver<'_> {
        /// Whether `tool` gets a script: `corepack` only while an
        /// installed major ships it, the others while any major is
        /// installed.
        pub(super) fn serves(&self, tool: &str) -> bool {
            self.fallback(tool).is_some()
        }

        /// The newest major that has `tool`, which runs it when no version
        /// file, site or other program names one: the newest major, or for
        /// `corepack` the newest that ships it.
        fn fallback(&self, tool: &str) -> Option<&str> {
            self.majors
                .iter()
                .rev()
                .find(|target| match node_main(tool) {
                    Some(main) if tool == "corepack" => target.root.join(main).is_file(),
                    _ => true,
                })
                .map(|target| target.major.as_str())
        }

        /// The script for `tool`: the major resolved as the module notes
        /// say, then that version's `node`, with the command's script for
        /// `npm`, `npx` and `corepack`.
        pub(super) fn script(&self, tool: &str) -> Result<String> {
            let mut text = format!(
                "{SHEBANG}\n{MARKER}\n\
                 # {tool} on the Node major of the current folder: its .nvmrc or .node-version,\n\
                 # else the site that holds it, else the first {tool} on PATH after ours,\n\
                 # else the newest installed major with {tool}. Rewritten by\n\
                 # {DISPLAY_NAME} whenever runtimes or sites change.\n\
                 set -f\n\
                 _l_tool={}\n\
                 _l_app={}\n\
                 _l_newest={}\n\
                 _l_fallback={}\n\
                 _l_helpers={}\n\
                 _l_self={}\n\
                 _l_marker={}\n\
                 _l_legacy={}\n\
                 _l_main={}\n{HELPER}",
                sh_str(tool)?,
                sh_str(DISPLAY_NAME)?,
                sh_str(
                    self.majors
                        .last()
                        .map_or("", |target| target.major.as_str())
                )?,
                sh_str(self.fallback(tool).unwrap_or(""))?,
                sh_str(self.helper_path)?,
                sh_path(self.own_dir)?,
                sh_str(MARKER)?,
                sh_str(LEGACY_MARKER)?,
                sh_str(node_main(tool).unwrap_or(""))?,
            );
            text.push_str("_l_node_major() {\n\tcase $1 in\n");
            for target in self.majors {
                // Both folders go on the PATH the major runs with, where a
                // ':' would split them.
                if let Some(folder) = [&target.root, &target.prefix]
                    .into_iter()
                    .find(|folder| folder.to_string_lossy().contains(':'))
                {
                    let message = format!(
                        "Node {} is in a folder whose path holds a ':', which PATH cannot \
                         carry: {}",
                        target.major,
                        plain_text(folder)?
                    );
                    text.push_str(&format!(
                        "\t{}) _l_fail {} ;;\n",
                        sh_str(&target.major)?,
                        sh_str(&message)?
                    ));
                    continue;
                }
                text.push_str(&format!(
                    "\t{}) _l_root={}; _l_prefix={} ;;\n",
                    sh_str(&target.major)?,
                    sh_path(&target.root)?,
                    sh_path(&target.prefix)?
                ));
            }
            text.push_str("\t*) return 1 ;;\n\tesac\n}\n");
            text.push_str("_l_to_codename() {\n\tcase $1 in\n");
            for (codename, major) in NODE_CODENAMES {
                text.push_str(&format!("\tlts/{codename}) _l_major={major} ;;\n"));
            }
            text.push_str("\t*) return 1 ;;\n\tesac\n}\n");
            text.push_str("_l_node_site() {\n");
            for row in self.sites {
                text.push_str(&format!(
                    "\t_l_site {} {} {}\n",
                    sh_str(&row.root)?,
                    sh_str(&row.node)?,
                    sh_str(&row.slug)?
                ));
            }
            text.push_str("\t:\n}\n");
            text.push_str(&fill(NODE_RESOLVE, &[("@GUARD@", HANDOVER_GUARD)]));
            if tool == "corepack" {
                text.push_str(COREPACK_INSTALL_DIRECTORY);
            }
            text.push_str(NODE_EXEC);
            Ok(text)
        }
    }

    /// The major resolution every Node script shares. `$@` is untouched
    /// here. The hand-over goes only to a program on PATH after the first
    /// entry of ours (the launcher folder or a stub), since one before it
    /// called us; only [`HANDOVER_GUARD`] is exported, before any other
    /// variable of ours.
    const NODE_RESOLVE: &str = r#"_l_clean() {
	printf '%s' "$1" | _l_run tr -c '[:print:]' '?'
}
_l_fail() {
	printf '%s: %s\n' "$_l_tool" "$1" >&2
	exit 1
}
_l_number() {
	case $1 in
	0) return 0 ;;
	'' | 0* | *[!0-9]*) return 1 ;;
	esac
	[ ${#1} -le 3 ]
}
_l_owned() {
	[ -f "$1" ] && [ ! -L "$1" ] || return 1
	_l_owner=$(_l_run ls -nd -- "$1" 2>/dev/null | _l_run awk '{ print $3 }')
	[ "$_l_owner" = 0 ] || [ "$_l_owner" = "$(_l_run id -u)" ]
}
_l_to_major() {
	_l_text=$(printf '%s' "$1" | _l_run tr '[:upper:]' '[:lower:]')
	case $_l_text in
	'lts/*' | node | stable | latest)
		_l_major=$_l_newest
		return 0
		;;
	lts/*) _l_to_codename "$_l_text"; return ;;
	esac
	_l_text=${_l_text#v}
	_l_major=${_l_text%%.*}
	_l_number "$_l_major" || return 1
	_l_text=${_l_text#"$_l_major"}
	[ -n "$_l_text" ] || return 0
	case $_l_text in .*) ;; *) return 1 ;; esac
	_l_text=${_l_text#.}
	_l_minor=${_l_text%%.*}
	_l_number "$_l_minor" || return 1
	_l_text=${_l_text#"$_l_minor"}
	[ -n "$_l_text" ] || return 0
	case $_l_text in .*) ;; *) return 1 ;; esac
	_l_number "${_l_text#.}"
}
_l_major=
_l_from=
_l_cwd=$(pwd -P 2>/dev/null) || _l_cwd=
_l_dir=${_l_cwd%/}
while [ -n "$_l_cwd" ]; do
	for _l_name in .nvmrc .node-version; do
		_l_file=$_l_dir/$_l_name
		_l_owned "$_l_file" || continue
		_l_first=$(_l_run dd if="$_l_file" bs=256 count=1 2>/dev/null | _l_run sed -n 's/#.*//;s/^[[:space:]]*//;s/[[:space:]]*$//;/./{p;q;}')
		_l_to_major "$_l_first" || _l_fail "$(_l_clean "$_l_file") does not name a Node version such as 22"
		_l_from=$(_l_clean "$_l_file")
		break 2
	done
	[ -n "$_l_dir" ] || break
	_l_dir=${_l_dir%/*}
done
if [ -z "$_l_from" ] && [ -n "$_l_cwd" ]; then
	_l_depth=-1
	_l_site() {
		case $_l_cwd/ in
		"$1"/*)
			if [ ${#1} -gt "$_l_depth" ]; then
				_l_depth=${#1}
				_l_major=$2
				_l_from="the site $3"
			fi
			;;
		esac
	}
	_l_node_site
	[ -n "$_l_major" ] || _l_from=
fi
if [ -z "$_l_from" ]; then
	_l_rest=${PATH-}:
	_l_hops=0
	case ${@GUARD@-} in
	"$_l_tool:$$:"*) _l_rest= ;;
	"$_l_tool:"*:*) _l_hops=${@GUARD@##*:} ;;
	esac
	case $_l_hops in [0-7]) ;; *) _l_rest= ;; esac
	_l_seen=0
	while [ -n "$_l_rest" ]; do
		_l_dir=${_l_rest%%:*}
		_l_rest=${_l_rest#*:}
		case $_l_dir in /*) ;; *) continue ;; esac
		if [ "$_l_dir" = "$_l_self" ]; then
			_l_seen=1
			continue
		fi
		_l_candidate=$_l_dir/$_l_tool
		{ [ -f "$_l_candidate" ] && [ -x "$_l_candidate" ]; } || continue
		_l_line2=
		{ IFS= read -r _l_line1 && IFS= read -r _l_line2; } 2>/dev/null <"$_l_candidate"
		case $_l_line2 in
		"$_l_marker" | "$_l_legacy")
			_l_seen=1
			continue
			;;
		esac
		[ "$_l_seen" = 1 ] || continue
		@GUARD@=$_l_tool:$$:$((_l_hops + 1))
		export @GUARD@
		exec "$_l_candidate" "$@"
	done
	_l_major=$_l_fallback
	_l_from="the newest installed major with $_l_tool"
fi
_l_node_major "$_l_major" || _l_fail "Node $_l_major (from $_l_from) is not installed: install it in $_l_app → Node"
if [ -n "$_l_main" ]; then
	_l_main=$_l_root/$_l_main
	[ -f "$_l_main" ] || _l_fail "Node $_l_major has no $_l_tool"
fi
PATH=$_l_root/bin:$_l_prefix/bin${PATH:+:$PATH}
export PATH
if [ -z "${NPM_CONFIG_PREFIX+x}${npm_config_prefix+x}${NPM_CONFIG_GLOBALCONFIG+x}${npm_config_globalconfig+x}" ] && [ -f "$_l_prefix/etc/npmrc" ]; then
	NPM_CONFIG_GLOBALCONFIG=$_l_prefix/etc/npmrc
	export NPM_CONFIG_GLOBALCONFIG
fi
"#;

    /// The run every Node script ends with.
    const NODE_EXEC: &str = r#"[ -z "$_l_main" ] || exec "$_l_root/bin/node" "$_l_main" "$@"
exec "$_l_root/bin/node" "$@"
"#;

    /// Before the Node tail of `corepack`: `enable` and `disable` without
    /// an `--install-directory` (as corepack's option parser reads it,
    /// whole, with its value after `=` or as the next argument) get the
    /// major's npm global `bin`, so corepack's yarn and pnpm links never
    /// land in the verified runtime folder, where its default (the folder
    /// of the `corepack` it finds first on PATH) would put them.
    const COREPACK_INSTALL_DIRECTORY: &str = r#"case ${1-} in
enable | disable)
	_l_given=0
	for _l_arg in "$@"; do
		case $_l_arg in
		--) break ;;
		--install-directory | --install-directory=*)
			_l_given=1
			break
			;;
		esac
	done
	if [ "$_l_given" = 0 ] && [ -d "$_l_prefix/bin" ]; then
		_l_verb=$1
		shift
		set -- "$_l_verb" --install-directory "$_l_prefix/bin" "$@"
	fi
	;;
esac
"#;

    /// A MySQL client launcher: the option file first, only when the user
    /// targets nothing. Then the tool runs with its own defaults when an
    /// argument before `--` names the option files or a login path
    /// (`--login-path=X`), or names a host, port, socket, protocol or DNS
    /// SRV name, or when the environment names a host, port or socket.
    /// `mysql_config_editor` always runs plain.
    ///
    /// Read as MySQL 8.4's `my_getopt` reads them: a long option only by
    /// its whole name (no abbreviations; `-` and `_` alike), also behind
    /// `skip-`, `disable-`, `enable-`, `maximum-` or `loose-`, with its
    /// value after `=` or as the next argument; short options bundled in
    /// one word, where the first one that takes a value takes the rest of
    /// the word (`-Ah db` names a host, `-pshh` and `-uhenry` do not).
    pub(super) fn mysql_script(tool: &str, program: &Path, cnf: &Path) -> Result<String> {
        let mut text = format!(
            "{SHEBANG}\n{MARKER}\n\
             # {tool} on {DISPLAY_NAME}'s MySQL server unless you name a host, port or socket;\n\
             # ~/.my.cnf and your own options still win.\n\
             _l_bin={}\n",
            sh_path(program)?
        );
        if tool == "mysql_config_editor" {
            text.push_str("exec \"$_l_bin\" \"$@\"\n");
            return Ok(text);
        }
        let (required, optional) = mysql_short_values(tool).ok_or_else(|| {
            Error::Internal(format!("{tool} is not a MySQL client the launchers know"))
        })?;
        text.push_str(&format!("_l_cnf={}\n", sh_path(cnf)?));
        text.push_str(&fill(
            MYSQL_BODY,
            &[("@REQUIRED@", required), ("@OPTIONAL@", optional)],
        ));
        Ok(text)
    }

    /// Each client's short options that take a value, other than `-h`,
    /// `-P` and `-S` (from its `my_long_options` in MySQL 8.4): those whose
    /// value is the rest of the word or else the next argument, and those
    /// whose value can only be the rest of the word.
    pub(super) fn mysql_short_values(tool: &str) -> Option<(&'static str, &'static str)> {
        Some(match tool {
            "mysql" => ("Deu", "#p"),
            "mysqldump" => ("Truw", "#p"),
            "mysqladmin" => ("ciu", "#pw"),
            "mysqlcheck" => ("u", "#p"),
            "mysqlimport" | "mysqlshow" => ("cu", "#p"),
            "mysqlslap" => ("Fceiqxyu", "#p"),
            "mysqlbinlog" => ("djloru", "#p"),
            _ => return None,
        })
    }

    const MYSQL_BODY: &str = r#"[ -z "${MYSQL_HOST-}${MYSQL_TCP_PORT-}${MYSQL_UNIX_PORT-}" ] || exec "$_l_bin" "$@"
_l_value=0
for _l_arg in "$@"; do
	if [ "$_l_value" = 1 ]; then
		_l_value=0
		continue
	fi
	case $_l_arg in
	--) break ;;
	--no-defaults* | --defaults-file=* | --defaults-extra-file=* | --login-path=*)
		exec "$_l_bin" "$@"
		;;
	--*)
		_l_name=${_l_arg#--}
		_l_name=${_l_name%%=*}
		while :; do
			case $_l_name in
			skip[-_]?* | disable[-_]?* | enable[-_]?* | maximum[-_]?* | loose[-_]?*)
				_l_name=${_l_name#*[-_]}
				;;
			*) break ;;
			esac
		done
		case $_l_name in
		host | port | socket | protocol | dns[-_]srv[-_]name) exec "$_l_bin" "$@" ;;
		esac
		;;
	-?*)
		_l_rest=${_l_arg#-}
		while [ -n "$_l_rest" ]; do
			_l_char=${_l_rest%"${_l_rest#?}"}
			_l_rest=${_l_rest#?}
			case $_l_char in
			[hPS]) exec "$_l_bin" "$@" ;;
			[@REQUIRED@])
				[ -n "$_l_rest" ] || _l_value=1
				break
				;;
			[@OPTIONAL@]) break ;;
			esac
		done
		;;
	esac
done
exec "$_l_bin" --defaults-extra-file="$_l_cnf" "$@"
"#;

    /// `valkey-cli` or `redis-cli`: the Valkey CLI on our port, only when no
    /// `-h`, `-p`, `-s` or `-u` comes before the command. valkey-cli's
    /// `parseOptions` matches each option whole, exits on an unknown one and
    /// takes the first other argument as the command; any option is taken to
    /// have one value here, so a value is never read as the command.
    pub(super) fn valkey_script(tool: &str, program: &Path) -> Result<String> {
        Ok(format!(
            "{SHEBANG}\n{MARKER}\n\
             # {tool} on {DISPLAY_NAME}'s Valkey server unless you give -h, -p, -s or -u.\n\
             _l_bin={}\n\
             _l_port={}\n{VALKEY_BODY}",
            sh_path(program)?,
            ports::VALKEY
        ))
    }

    const VALKEY_BODY: &str = r#"_l_option=0
for _l_arg in "$@"; do
	case $_l_arg in
	-h | -p | -s | -u) exec "$_l_bin" "$@" ;;
	-*) _l_option=1 ;;
	*)
		[ "$_l_option" = 1 ] || break
		_l_option=0
		;;
	esac
done
exec "$_l_bin" -p "$_l_port" "$@"
"#;

    /// A PostgreSQL client launcher: our server (`host`, the port, and the
    /// user `postgres`), and only when the user targets nothing. All three go
    /// first as `--host=`, `--port=` and `--username=`, so they never reach
    /// the environment of what the client starts (`\!` in `psql`). The tool
    /// runs untouched when `PGHOST`, `PGHOSTADDR`, `PGPORT` or `PGSERVICE` is
    /// set (even empty), or when an argument names a host or port, or gives
    /// a connection string (a value with `=`, or one starting
    /// `postgresql://` or `postgres://`) where the tool reads a database to
    /// connect to. A plain database name keeps our server. A user named by
    /// `-U`, `PGUSER` (even empty) or `psql`'s user operand (the operand
    /// after the database, which `-d` may give) keeps our server with that
    /// user: `--username=` is added only when none is.
    ///
    /// Read as glibc's `getopt_long` reads them for these tools: options
    /// anywhere before `--`, after operands too; a long option by its whole
    /// name or any unambiguous prefix, its value after `=` or as the next
    /// argument; short options bundled, the first that takes a value taking
    /// the rest of the word or else the next argument. Only `psql` and
    /// `pg_dump` take a database as an operand, before or after `--`.
    pub(super) fn postgresql_script(
        tool: &str,
        program: &Path,
        host: &str,
        port: u16,
    ) -> Result<String> {
        let options = postgresql_options(tool).ok_or_else(|| {
            Error::Internal(format!(
                "{tool} is not a PostgreSQL client the launchers know"
            ))
        })?;
        let mut short = String::new();
        if !options.short_dbs.is_empty() {
            short.push_str(&format!("\t\t\t[{}]) _l_kind=d ;;\n", options.short_dbs));
        }
        if !options.short_values.is_empty() {
            short.push_str(&format!("\t\t\t[{}]) _l_kind=v ;;\n", options.short_values));
        }
        let mut text = format!(
            "{SHEBANG}\n{MARKER}\n\
             # {tool} on {DISPLAY_NAME}'s PostgreSQL server as postgres unless you name a\n\
             # host, port, service or connection string; a user you name changes only the user.\n\
             _l_bin={}\n\
             _l_host={}\n\
             _l_port={port}\n\
             _l_user='postgres'\n\
             _l_longs={}\n\
             _l_operand={}\n\
             _l_operand_user={}\n",
            sh_path(program)?,
            sh_str(host)?,
            sh_str(options.longs)?,
            u8::from(options.operand_db),
            u8::from(options.operand_user),
        );
        text.push_str(&fill(POSTGRESQL_BODY, &[("@SHORT@", &short)]));
        Ok(text)
    }

    /// The host the PostgreSQL launchers name: the server's private socket
    /// folder whenever it has one, as the MySQL clients use the socket,
    /// else `127.0.0.1`. libpq reads a `,` in a host as a list with no
    /// escape, so a socket folder holding one gets TCP too.
    pub(super) fn postgresql_host(paths: &Paths, port: u16) -> Result<String> {
        Ok(match config::postgresql_socket_dir(paths, port)? {
            Some(run) if !plain_text(&run)?.contains(',') => plain_text(&run)?.to_owned(),
            _ => "127.0.0.1".to_owned(),
        })
    }

    /// One PostgreSQL client's options, from its `getopt_long` call and its
    /// long option table in PostgreSQL 18. `-h` (host), `-p` (port) and `-U`
    /// (user) are the same in every tool and not listed.
    pub(super) struct PostgresqlOptions {
        /// Short options whose value may be a connection string.
        pub(super) short_dbs: &'static str,
        /// The other short options that take a value.
        pub(super) short_values: &'static str,
        /// Every long option as `name:kind`, space-separated: `h` host,
        /// `p` port, `U` user, `d` a database that may be a connection
        /// string, `v` another value, `f` no value.
        pub(super) longs: &'static str,
        /// Whether an operand may be the database (`psql`, `pg_dump`).
        pub(super) operand_db: bool,
        /// Whether the operand after the database (an operand, or `-d`'s
        /// value) is the user (`psql`).
        pub(super) operand_user: bool,
    }

    pub(super) fn postgresql_options(tool: &str) -> Option<PostgresqlOptions> {
        let (short_dbs, short_values, longs, operand_db) = match tool {
            "psql" => (
                "d",
                "cfFLoPRTv",
                "echo-all:f no-align:f command:v dbname:d echo-queries:f echo-errors:f \
                 echo-hidden:f file:v field-separator:v field-separator-zero:f host:h html:f \
                 list:f log-file:v no-readline:f single-transaction:f output:v port:p pset:v \
                 quiet:f record-separator:v record-separator-zero:f single-step:f \
                 single-line:f tuples-only:f table-attr:v username:U set:v variable:v \
                 version:f no-password:f password:f expanded:f no-psqlrc:f help:f csv:f",
                true,
            ),
            "pg_dump" => (
                "d",
                "eEfFjnNStTZ",
                "data-only:f blobs:f large-objects:f no-blobs:f no-large-objects:f clean:f \
                 create:f dbname:d extension:v file:v format:v host:h jobs:v no-reconnect:f \
                 no-owner:f port:p schema:v exclude-schema:v schema-only:f superuser:v \
                 table:v exclude-table:v no-password:f password:f username:U verbose:f \
                 no-privileges:f no-acl:f compress:v encoding:v help:f version:f \
                 attribute-inserts:f binary-upgrade:f column-inserts:f \
                 disable-dollar-quoting:f disable-triggers:f enable-row-security:f \
                 exclude-table-data:v extra-float-digits:v if-exists:f inserts:f \
                 lock-wait-timeout:v no-table-access-method:f no-tablespaces:f \
                 quote-all-identifiers:f load-via-partition-root:f role:v section:v \
                 serializable-deferrable:f snapshot:v statistics:f statistics-only:f \
                 strict-names:f use-set-session-authorization:f no-comments:f no-data:f \
                 no-policies:f no-publications:f no-schema:f no-security-labels:f \
                 no-statistics:f no-subscriptions:f no-toast-compression:f \
                 no-unlogged-table-data:f no-sync:f on-conflict-do-nothing:f \
                 rows-per-insert:v include-foreign-data:v table-and-children:v \
                 exclude-table-and-children:v exclude-table-data-and-children:v \
                 sync-method:v filter:v exclude-extension:v sequence-data:f restrict-key:v",
                true,
            ),
            // `-l` names the database to connect to first, which pg_dumpall
            // reads as a connection string too.
            "pg_dumpall" => (
                "dl",
                "EfS",
                "data-only:f clean:f encoding:v file:v globals-only:f host:h dbname:d \
                 database:d no-owner:f port:p roles-only:f schema-only:f superuser:v \
                 tablespaces-only:f username:U verbose:f no-password:f password:f \
                 no-privileges:f no-acl:f attribute-inserts:f binary-upgrade:f \
                 column-inserts:f disable-dollar-quoting:f disable-triggers:f \
                 exclude-database:v extra-float-digits:v if-exists:f inserts:f \
                 lock-wait-timeout:v no-table-access-method:f no-tablespaces:f \
                 quote-all-identifiers:f load-via-partition-root:f role:v \
                 use-set-session-authorization:f no-comments:f no-data:f no-policies:f \
                 no-publications:f no-role-passwords:f no-schema:f no-security-labels:f \
                 no-subscriptions:f no-statistics:f no-sync:f no-toast-compression:f \
                 no-unlogged-table-data:f on-conflict-do-nothing:f rows-per-insert:v \
                 statistics:f statistics-only:f filter:v sequence-data:f restrict-key:v",
                false,
            ),
            // The operand is the archive file.
            "pg_restore" => (
                "d",
                "fFIjLnNPStT",
                "clean:f create:f data-only:f dbname:d exit-on-error:f exclude-schema:v \
                 file:v format:v function:v host:h index:v jobs:v list:f no-privileges:f \
                 no-acl:f no-owner:f no-reconnect:f port:p no-password:f password:f \
                 schema:v schema-only:f superuser:v table:v trigger:v use-list:v \
                 username:U verbose:f single-transaction:f disable-triggers:f \
                 enable-row-security:f if-exists:f no-data-for-failed-tables:f \
                 no-table-access-method:f no-tablespaces:f role:v section:v \
                 strict-names:f transaction-size:v use-set-session-authorization:f \
                 no-comments:f no-data:f no-policies:f no-publications:f no-schema:f \
                 no-security-labels:f no-subscriptions:f no-statistics:f statistics:f \
                 statistics-only:f filter:v restrict-key:v",
                false,
            ),
            // The operands are the database or role to create or drop; the
            // server is reached through --maintenance-db.
            "createdb" => (
                "",
                "DElOST",
                "host:h port:p username:U no-password:f password:f echo:f owner:v \
                 tablespace:v template:v encoding:v strategy:v lc-collate:v lc-ctype:v \
                 locale:v maintenance-db:d locale-provider:v builtin-locale:v \
                 icu-locale:v icu-rules:v",
                false,
            ),
            "dropdb" => (
                "",
                "",
                "host:h port:p username:U no-password:f password:f echo:f interactive:f \
                 if-exists:f maintenance-db:d force:f",
                false,
            ),
            "createuser" => (
                "",
                "acgmv",
                "with-admin:v connection-limit:v createdb:f no-createdb:f echo:f \
                 encrypted:f role:v member-of:v host:h inherit:f no-inherit:f login:f \
                 no-login:f with-member:v port:p pwprompt:f createrole:f no-createrole:f \
                 superuser:f no-superuser:f username:U valid-until:v no-password:f \
                 password:f replication:f no-replication:f interactive:f bypassrls:f \
                 no-bypassrls:f",
                false,
            ),
            "dropuser" => (
                "",
                "",
                "host:h port:p username:U no-password:f password:f echo:f interactive:f \
                 if-exists:f",
                false,
            ),
            "pg_isready" => (
                "d",
                "t",
                "dbname:d host:h port:p quiet:f timeout:v username:U",
                false,
            ),
            _ => return None,
        };
        Some(PostgresqlOptions {
            short_dbs,
            short_values,
            longs,
            operand_db,
            operand_user: tool == "psql",
        })
    }

    /// The scan every PostgreSQL launcher shares. `_l_long` resolves a long
    /// name as glibc does: an exact name wins, else the one name it is a
    /// prefix of (several of one kind count as that kind; mixed ones are
    /// glibc's "ambiguous" error and add nothing to decide). Help and
    /// version run with nothing added: every tool but `psql` reads them
    /// only as the first argument.
    const POSTGRESQL_BODY: &str = r#"case ${1-} in
--help | --version | -V | '-?') exec "$_l_bin" "$@" ;;
esac
[ -z "${PGHOST+x}${PGHOSTADDR+x}${PGPORT+x}${PGSERVICE+x}" ] || exec "$_l_bin" "$@"
_l_conninfo() {
	case $1 in
	*=* | postgresql://* | postgres://*) return 0 ;;
	esac
	return 1
}
_l_targets() {
	case $1 in
	d)
		_l_db_option=1
		_l_conninfo "$2"
		;;
	U)
		_l_named_user=1
		return 1
		;;
	*) return 1 ;;
	esac
}
_l_long() {
	_l_kind=
	_l_found=
	_l_left=$_l_longs
	while [ -n "$_l_left" ]; do
		_l_entry=${_l_left%%" "*}
		_l_left=${_l_left#"$_l_entry"}
		_l_left=${_l_left#" "}
		case ${_l_entry%:*} in
		"$1")
			_l_kind=${_l_entry##*:}
			return
			;;
		"$1"*)
			if [ -z "$_l_found" ]; then
				_l_found=${_l_entry##*:}
			elif [ "$_l_found" != "${_l_entry##*:}" ]; then
				_l_found=-
			fi
			;;
		esac
	done
	[ "$_l_found" = - ] || _l_kind=$_l_found
}
_l_named_user=0
_l_db_option=0
_l_operands=0
_l_value=
_l_options=1
for _l_arg in "$@"; do
	if [ -n "$_l_value" ]; then
		! _l_targets "$_l_value" "$_l_arg" || exec "$_l_bin" "$@"
		_l_value=
		continue
	fi
	case $_l_options$_l_arg in
	1--)
		_l_options=0
		continue
		;;
	1--*)
		_l_name=${_l_arg#--}
		_l_long "${_l_name%%=*}"
		case $_l_kind in
		h | p) exec "$_l_bin" "$@" ;;
		'' | f) continue ;;
		esac
		case $_l_name in
		*=*) ! _l_targets "$_l_kind" "${_l_name#*=}" || exec "$_l_bin" "$@" ;;
		*) _l_value=$_l_kind ;;
		esac
		continue
		;;
	1-?*)
		_l_rest=${_l_arg#-}
		while [ -n "$_l_rest" ]; do
			_l_char=${_l_rest%"${_l_rest#?}"}
			_l_rest=${_l_rest#?}
			case $_l_char in
			[hp]) exec "$_l_bin" "$@" ;;
			U) _l_kind=U ;;
@SHORT@			*) continue ;;
			esac
			if [ -n "$_l_rest" ]; then
				! _l_targets "$_l_kind" "$_l_rest" || exec "$_l_bin" "$@"
			else
				_l_value=$_l_kind
			fi
			break
		done
		continue
		;;
	esac
	[ "$_l_operand" = 0 ] || ! _l_conninfo "$_l_arg" || exec "$_l_bin" "$@"
	_l_operands=$((_l_operands + 1))
done
[ "$_l_operand_user" = 0 ] || [ $((_l_operands + _l_db_option)) -lt 2 ] || _l_named_user=1
if [ "$_l_named_user" = 0 ] && [ -z "${PGUSER+x}" ]; then
	set -- --username="$_l_user" "$@"
fi
exec "$_l_bin" --host="$_l_host" --port="$_l_port" "$@"
"#;

    /// `<data>/launchers/mysql-client.cnf`: the socket for every client and
    /// `root` for each launched tool in its own group. No port and no host:
    /// a client with no host uses `localhost`, which is the socket, and a
    /// host from `~/.my.cnf` keeps its own port. MySQL reads this file
    /// before `~/.my.cnf`, and a later value wins.
    pub(super) fn mysql_cnf(paths: &Paths) -> Result<String> {
        let socket = cnf_value(&paths.run_dir().join("mysql.sock"))?;
        let mut text = format!(
            "# Generated by {DISPLAY_NAME} for the MySQL client commands; rewritten at\n\
             # every change. ~/.my.cnf and the options you type still win.\n\
             [client]\n\
             socket = {socket}\n"
        );
        for (tool, runtime) in TOOLS {
            if runtime == "mysql" && tool != "mysql_config_editor" {
                text.push_str(&format!("\n[{tool}]\nuser = root\n"));
            }
        }
        Ok(text)
    }

    /// A path double-quoted for a MySQL option file, as the server's own
    /// config writes it: `\` and `"` escaped; no control character.
    fn cnf_value(path: &Path) -> Result<String> {
        let text = plain_text(path)?;
        Ok(format!(
            "\"{}\"",
            text.replace('\\', "\\\\").replace('"', "\\\"")
        ))
    }

    /// `<data>/launchers/enter <folder>`: the user's shell in `folder` with
    /// the launcher folder first on PATH; `/bin/sh` when `$SHELL` is not an
    /// absolute path to an executable file. A launcher folder whose path
    /// holds a `:` would split PATH, so that script only says so and fails.
    pub(super) fn enter_text(scripts: &Path) -> Result<String> {
        if let Some(message) = path_split_message(scripts)? {
            return Ok(format!(
                "{SHEBANG}\n{MARKER}\n\
                 printf '%s\\n' {} >&2\n\
                 exit 1\n",
                sh_str(&format!("enter: {message}"))?
            ));
        }
        Ok(format!(
            "{SHEBANG}\n{MARKER}\n\
             # Opens your shell in the folder given, with the launcher folder first on PATH.\n\
             _l_bin={}\n{ENTER_BODY}",
            sh_path(scripts)?
        ))
    }

    /// Why `folder` cannot go on PATH, when its path holds a `:`, PATH's
    /// separator, which has no escape.
    fn path_split_message(folder: &Path) -> Result<Option<String>> {
        let text = plain_text(folder)?;
        Ok(text.contains(':').then(|| {
            format!(
                "the terminal commands are in a folder whose path holds a ':', which PATH \
                 cannot carry: {text}"
            )
        }))
    }

    const ENTER_BODY: &str = r#"case ${1-} in
/*) cd "$1" || exit 1 ;;
*)
	printf '%s\n' 'enter: the folder must be an absolute path' >&2
	exit 2
	;;
esac
PATH=$_l_bin${PATH:+:$PATH}
export PATH
case ${SHELL-} in
/*) [ -f "$SHELL" ] && [ -x "$SHELL" ] && exec "$SHELL" ;;
esac
exec /bin/sh
"#;

    // ---- The stubs in ~/.local/bin ---------------------------------------

    /// The stub for `tool` in `own_dir`, running `target`. Fixed per tool and
    /// profile and free of any product name. Without the target, the PATH
    /// walk skips relative entries, its own folder and any file carrying
    /// either marker, so stubs and old shims on PATH cannot call each other,
    /// and everything before the first of those, which called it.
    pub(super) fn stub(tool: &str, target: &Path, own_dir: &Path) -> Result<String> {
        Ok(fill(
            STUB,
            &[
                ("@TOOL@", tool),
                ("@TARGET@", &sh_path(target)?),
                ("@SELF@", &sh_path(own_dir)?),
                ("@MARKER@", MARKER),
                ("@MARKER_Q@", &sh_str(MARKER)?),
                ("@LEGACY_Q@", &sh_str(LEGACY_MARKER)?),
                ("@GUARD@", HANDOVER_GUARD),
            ],
        ))
    }

    /// `template` with each `@KEY@` replaced in one pass, so a value that
    /// happens to hold another key is never expanded again.
    fn fill(template: &str, values: &[(&str, &str)]) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        'scan: while let Some(start) = rest.find('@') {
            out.push_str(&rest[..start]);
            let at = &rest[start..];
            for (key, value) in values {
                if let Some(tail) = at.strip_prefix(key) {
                    out.push_str(value);
                    rest = tail;
                    continue 'scan;
                }
            }
            out.push('@');
            rest = &at[1..];
        }
        out.push_str(rest);
        out
    }

    /// The PATH is split by hand, never through `IFS`, so the program run
    /// gets the caller's `IFS` and every variable of the caller untouched
    /// (ours are named `_l_*`). As in the Node scripts, only a program
    /// after the first entry of ours is run, under [`HANDOVER_GUARD`].
    const STUB: &str = r#"#!/bin/sh
@MARKER@
# Runs @TOOL@ from the launcher folder; without it, the next @TOOL@ on PATH.
_l_target=@TARGET@
if [ -x "$_l_target" ]; then
	exec "$_l_target" "$@"
fi
_l_self=@SELF@
_l_rest=${PATH-}:
_l_hops=0
case ${@GUARD@-} in
"@TOOL@:$$:"*) _l_rest= ;;
"@TOOL@:"*:*) _l_hops=${@GUARD@##*:} ;;
esac
case $_l_hops in [0-7]) ;; *) _l_rest= ;; esac
_l_seen=0
while [ -n "$_l_rest" ]; do
	_l_dir=${_l_rest%%:*}
	_l_rest=${_l_rest#*:}
	case $_l_dir in /*) ;; *) continue ;; esac
	if [ "$_l_dir" = "$_l_self" ]; then
		_l_seen=1
		continue
	fi
	_l_candidate=$_l_dir/@TOOL@
	{ [ -f "$_l_candidate" ] && [ -x "$_l_candidate" ]; } || continue
	_l_line2=
	{ IFS= read -r _l_line1 && IFS= read -r _l_line2; } 2>/dev/null <"$_l_candidate"
	case $_l_line2 in
	@MARKER_Q@ | @LEGACY_Q@)
		_l_seen=1
		continue
		;;
	esac
	[ "$_l_seen" = 1 ] || continue
	@GUARD@=@TOOL@:$$:$((_l_hops + 1))
	export @GUARD@
	exec "$_l_candidate" "$@"
done
printf '%s\n' '@TOOL@: command not found' >&2
exit 127
"#;

    /// Writes the missing stubs for `wanted` and refreshes ours, and removes
    /// ours for every other tool; a foreign entry is left as it is.
    /// `~/.local/bin` is created only when a stub is wanted.
    pub(super) fn write_stubs(
        home: &Path,
        scripts: &Path,
        wanted: &BTreeSet<&'static str>,
    ) -> Result<()> {
        let dir = if wanted.is_empty() {
            match existing_bin_dir(home)? {
                Some(dir) => dir,
                None => return Ok(()),
            }
        } else {
            ensure_bin_dir(home)?
        };
        for (tool, _) in TOOLS {
            let file = dir.join(tool);
            if !wanted.contains(tool) {
                remove_ours(&file)?;
                continue;
            }
            let text = stub(tool, &scripts.join(tool), &dir)?;
            match find(&file)? {
                Found::Foreign => {}
                Found::Missing => write_new(&file, &text)?,
                Found::Ours(id) => {
                    if fs::read(&file).ok().as_deref() != Some(text.as_bytes())
                        && still_same(&file, id)
                    {
                        replace(&file, &text, EXEC_MODE)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes our stubs under `home`; returns how many. A missing folder
    /// holds none.
    pub(super) fn remove_stubs(home: &Path) -> Result<usize> {
        let Some(dir) = existing_bin_dir(home)? else {
            return Ok(0);
        };
        let mut removed = 0;
        for (tool, _) in TOOLS {
            if remove_ours(&dir.join(tool))? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// [`remove_stubs`], where a linked `~/.local` or `~/.local/bin` holds
    /// none: nothing is ever written through a linked folder, so nothing
    /// behind one is ours, and nothing removed is not a failure.
    fn remove_stubs_unless_linked(home: &Path) -> Result<usize> {
        match remove_stubs(home) {
            Err(_) if linked_bin_dir(home) => Ok(0),
            other => other,
        }
    }

    fn remove_ours(file: &Path) -> Result<bool> {
        if let Found::Ours(id) = find(file)?
            && still_same(file, id)
        {
            return match fs::remove_file(file) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(Error::io("remove", file, e)),
            };
        }
        Ok(false)
    }

    /// Whether `~/.local` or `~/.local/bin` is a symbolic link.
    fn linked_bin_dir(home: &Path) -> bool {
        [home.join(".local"), bin_dir(home)]
            .iter()
            .any(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()))
    }

    /// Whether `PATH` lists `dir`: the same path (a trailing slash does not
    /// count) or the same folder through a link.
    pub(super) fn dir_on_path(path: Option<&OsStr>, dir: &Path) -> bool {
        let Some(path) = path else {
            return false;
        };
        let canonical = fs::canonicalize(dir).ok();
        std::env::split_paths(path)
            .filter(|entry| entry.is_absolute())
            .any(|entry| {
                entry == dir
                    || canonical.as_ref().is_some_and(|canonical| {
                        fs::canonicalize(&entry).ok().as_ref() == Some(canonical)
                    })
            })
    }

    /// The first executable `tool` on `PATH`, as the PATH entry joined with
    /// `tool`. Relative and empty entries are skipped, as the stubs skip
    /// them.
    pub(super) fn first_on_path(path: Option<&OsStr>, tool: &str) -> Option<PathBuf> {
        std::env::split_paths(path?)
            .filter(|entry| entry.is_absolute())
            .map(|entry| entry.join(tool))
            .find(|candidate| is_program(candidate))
    }

    /// A file's device and inode.
    pub(super) type FileId = (u64, u64);

    /// What is at a stub's path, with the identity of a file judged ours.
    pub(super) enum Found {
        Missing,
        Ours(FileId),
        Foreign,
    }

    /// Whether `file` is still the regular file `id` names, read just
    /// before it is replaced or removed. This narrows the window after
    /// [`find`]; without an exchanging rename it cannot close it.
    pub(super) fn still_same(file: &Path, id: FileId) -> bool {
        fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && (meta.dev(), meta.ino()) == id)
    }

    /// What is at `file`, without following a link there. A file is ours
    /// when its first two lines are the shebang and [`MARKER`] or
    /// [`LEGACY_MARKER`].
    pub(super) fn find(file: &Path) -> Result<Found> {
        let opened = match ck_sys::unix::open_no_follow(file) {
            Ok(opened) => opened,
            // A link (`O_NOFOLLOW` fails on it) or a file we cannot read is
            // never one we wrote.
            Err(e) => {
                return match fs::symlink_metadata(file) {
                    Ok(_) => Ok(Found::Foreign),
                    // A file where the folder should be holds no stub.
                    Err(_)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(Found::Missing)
                    }
                    Err(_) => Err(Error::io("open", file, e)),
                };
            }
        };
        let meta = opened
            .metadata()
            .map_err(|e| Error::io("inspect", file, e))?;
        if !meta.is_file() || meta.len() > MAX_STUB_BYTES {
            return Ok(Found::Foreign);
        }
        let mut bytes = Vec::new();
        opened
            .take(MAX_STUB_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io("read", file, e))?;
        let mut lines = bytes.split(|&byte| byte == b'\n');
        let ours = lines.next() == Some(SHEBANG.as_bytes())
            && lines
                .next()
                .is_some_and(|line| line == MARKER.as_bytes() || line == LEGACY_MARKER.as_bytes());
        Ok(if ours {
            Found::Ours((meta.dev(), meta.ino()))
        } else {
            Found::Foreign
        })
    }

    // ---- Quoting and files -------------------------------------------------

    /// `text` in single quotes for `sh`; one holding a control character
    /// is refused.
    pub(super) fn sh_str(text: &str) -> Result<String> {
        if text.chars().any(char::is_control) {
            return Err(Error::Internal(format!(
                "{} holds a control character, so no launcher is written for it",
                text.escape_debug()
            )));
        }
        Ok(format!("'{}'", text.replace('\'', r"'\''")))
    }

    /// An absolute UTF-8 `path` in single quotes for `sh`.
    pub(super) fn sh_path(path: &Path) -> Result<String> {
        sh_str(plain_text(path)?)
    }

    fn plain_text(path: &Path) -> Result<&str> {
        match path.to_str() {
            Some(text) if path.is_absolute() && !text.chars().any(char::is_control) => Ok(text),
            _ => Err(Error::Internal(format!(
                "{} is not a plain absolute UTF-8 path, so no launcher is written for it",
                path.display()
            ))),
        }
    }

    /// Writes `text` to `file` in a private folder of ours with `mode`, by
    /// a temporary file and a rename (`sh` reads a running script as it
    /// goes, so a script is never rewritten in place); a regular file with
    /// the same bytes and mode is left.
    fn write_private(file: &Path, text: &str, mode: u32) -> Result<()> {
        let same_mode = fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o7777 == mode);
        if same_mode && fs::read(file).ok().as_deref() == Some(text.as_bytes()) {
            return Ok(());
        }
        replace(file, text, mode)
    }

    /// Removes a file of our private folder; nothing there is fine.
    fn remove_file(file: &Path) -> Result<()> {
        match fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove", file, e)),
        }
    }

    /// Removes a folder of ours when it is a real folder; a link is removed
    /// as a link, never followed. Returns whether anything was there.
    fn remove_tree(dir: &Path) -> Result<bool> {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(dir)
                .map(|()| true)
                .map_err(|e| Error::io("remove", dir, e)),
            Ok(_) => fs::remove_file(dir)
                .map(|()| true)
                .map_err(|e| Error::io("remove", dir, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io("inspect", dir, e)),
        }
    }

    /// `<home>/.local/bin`, creating `.local` (0700) and `bin` (0755) when
    /// missing; an existing folder keeps its mode. A link or a file in
    /// either place is refused.
    fn ensure_bin_dir(home: &Path) -> Result<PathBuf> {
        if !fs::metadata(home).is_ok_and(|meta| meta.is_dir()) {
            return Err(Error::Internal(format!(
                "the home folder {} does not exist",
                home.display()
            )));
        }
        let local = home.join(".local");
        let bin = bin_dir(home);
        // `.local` also holds other programs' private data.
        for (dir, mode) in [(&local, LOCAL_MODE), (&bin, EXEC_MODE)] {
            if !real_dir(dir)? {
                match DirBuilder::new().mode(mode).create(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(Error::io("create", dir, e)),
                }
                if !real_dir(dir)? {
                    return Err(Error::Internal(format!(
                        "{} is not a folder",
                        dir.display()
                    )));
                }
            }
        }
        Ok(bin)
    }

    /// `<home>/.local/bin` when it exists; a link or a file in either
    /// place is refused.
    fn existing_bin_dir(home: &Path) -> Result<Option<PathBuf>> {
        let bin = bin_dir(home);
        for dir in [&home.join(".local"), &bin] {
            if !real_dir(dir)? {
                return Ok(None);
            }
        }
        Ok(Some(bin))
    }

    /// `Ok(true)` for a real folder, `Ok(false)` when nothing is there, and
    /// an error for a link or anything else.
    fn real_dir(dir: &Path) -> Result<bool> {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(meta) => {
                let what = if meta.file_type().is_symlink() {
                    "a symbolic link"
                } else {
                    "not a folder"
                };
                Err(Error::Internal(format!(
                    "{} is {what}; the terminal commands are not written through it",
                    dir.display()
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io("inspect", dir, e)),
        }
    }

    /// Creates `file` only if nothing is there: a full temporary file is
    /// hard-linked into place, which fails rather than replace something
    /// that appeared in the meantime.
    fn write_new(file: &Path, text: &str) -> Result<()> {
        let temp = write_temp(file, text, EXEC_MODE)?;
        let result = match fs::hard_link(&temp, file) {
            Ok(()) => Ok(()),
            // Something appeared since the inspection: it is left alone.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            // A folder without hard links: write in place, which also never
            // replaces anything.
            Err(_) => match create_new_file(file, text, EXEC_MODE) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(Error::io("create", file, e)),
            },
        };
        let _ = fs::remove_file(&temp);
        result
    }

    /// Replaces `file` atomically with a file of `mode`; a link at the
    /// path is replaced as a link, never followed.
    fn replace(file: &Path, text: &str, mode: u32) -> Result<()> {
        let temp = write_temp(file, text, mode)?;
        let result = fs::rename(&temp, file).map_err(|e| Error::io("replace", file, e));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// A new file of `mode` beside `file` holding `text`, flushed.
    fn write_temp(file: &Path, text: &str, mode: u32) -> Result<PathBuf> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = file
            .file_name()
            .ok_or_else(|| Error::Internal(format!("{} has no file name", file.display())))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = file.with_file_name(temp_name);
        create_new_file(&temp, text, mode).map_err(|e| Error::io("create", &temp, e))?;
        Ok(temp)
    }

    /// Creates `file` (never replacing anything) with `mode`, holding
    /// `text`, flushed. A file this call created and could not finish is
    /// removed; one that was already there is untouched.
    fn create_new_file(file: &Path, text: &str, mode: u32) -> io::Result<()> {
        let mut opened = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(file)?;
        // The umask may have taken bits off `mode`.
        let written = opened
            .set_permissions(Permissions::from_mode(mode))
            .and_then(|()| opened.write_all(text.as_bytes()))
            .and_then(|()| opened.sync_all());
        if written.is_err() {
            let _ = fs::remove_file(file);
        }
        written
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::path::{Path, PathBuf};

    use super::Status;
    use crate::error::{Error, Result};
    use crate::paths::Paths;

    pub(super) fn status(paths: &Paths) -> Result<Status> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn set_enabled(paths: &Paths, enabled: bool) -> Result<Status> {
        let _ = (paths, enabled);
        Err(not_supported())
    }

    pub(super) fn reconcile(paths: &Paths) -> Result<Status> {
        let _ = paths;
        Err(not_supported())
    }

    /// Nothing to write here, and never a failure for the callers that run
    /// on every OS (site saves, runtime changes, the engine start).
    pub(super) fn refresh(paths: &Paths) -> Result<()> {
        let _ = paths;
        Ok(())
    }

    pub(super) fn enter_script(paths: &Paths) -> Result<PathBuf> {
        let _ = paths;
        Err(not_supported())
    }

    pub(super) fn remove_all(paths: &Paths) -> Result<bool> {
        let _ = paths;
        Ok(false)
    }

    /// No npm global folder of ours here.
    pub(super) fn repoint_node_links(
        paths: &Paths,
        major: &str,
        old: &Path,
        new: &Path,
    ) -> Result<()> {
        let _ = (paths, major, old, new);
        Ok(())
    }

    fn not_supported() -> Error {
        Error::Internal("the terminal commands are not supported on this OS yet".to_owned())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    use super::imp::{
        Found, LEGACY_MARKER, MARKER, NodeResolver, NodeTarget, PhpTarget, Resolver, bin_dir, find,
        may_change, mysql_short_values, npmrc_text, postgresql_host, postgresql_options,
        reconcile_in, remove_all_in, status_with, still_same, stub, write_scripts,
    };
    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::config;
    use crate::layout;
    use crate::paths::{BuildKind, Profile};
    use crate::settings;
    use crate::site::{self, Site};
    use crate::test_support::{TempDir, spawn_guard};

    /// The tools the scripts call, and nothing of the user's.
    const SYSTEM_PATH: &str = "/usr/bin:/bin";

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let paths = Paths {
            home,
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        (root, paths)
    }

    fn executable(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A program that says which one ran, its `PHPRC`, and each argument.
    fn fake(tag: &str) -> String {
        format!(
            "#!/bin/sh\nprintf 'ran {tag}\\n'\nprintf 'PHPRC=%s\\n' \"${{PHPRC-unset}}\"\n\
             for arg; do printf '<%s>\\n' \"$arg\"; done\n"
        )
    }

    /// Plants `<runtimes>/<name>/<version>` with a fake program for each
    /// of `programs` in its `bin`.
    fn plant(paths: &Paths, name: &str, version: &str, programs: &[&str]) -> PathBuf {
        let dir = paths.runtime_dir(
            &RuntimeName::new(name).unwrap(),
            &RuntimeVersion::new(version).unwrap(),
        );
        fs::create_dir_all(dir.join("bin")).unwrap();
        for program in programs {
            executable(
                &dir.join("bin").join(program),
                &fake(&format!("{name} {program}")),
            );
        }
        dir
    }

    fn ini(paths: &Paths, line: &str) -> PathBuf {
        let ini = config::php_ini_path(paths, line);
        fs::create_dir_all(ini.parent().unwrap()).unwrap();
        fs::write(&ini, "").unwrap();
        ini
    }

    fn script(paths: &Paths, tool: &str) -> PathBuf {
        paths.launchers_dir().join("bin").join(tool)
    }

    fn run_in(program: &Path, cwd: &Path, path: &str, args: &[&str]) -> Output {
        let _guard = spawn_guard();
        Command::new(program)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", path)
            .output()
            .unwrap()
    }

    /// [`run_in`] for a run that might never end: after 10 s its whole
    /// process group is killed and the test fails.
    fn run_bounded(program: &Path, cwd: &Path, path: &str, args: &[&str]) -> Output {
        use std::os::unix::process::CommandExt;
        use std::time::{Duration, Instant};

        let _guard = spawn_guard();
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", path)
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let group = format!("-{}", child.id());
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", "--", &group])
                    .status();
                let _ = child.wait();
                panic!("{} still ran after 10 s", program.display());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait_with_output().unwrap()
    }

    fn stdout(out: &Output) -> String {
        String::from_utf8(out.stdout.clone()).unwrap()
    }

    fn stderr(out: &Output) -> String {
        String::from_utf8(out.stderr.clone()).unwrap()
    }

    fn site(slug: &str, root: &Path, line: &str) -> Site {
        Site {
            slug: slug.to_owned(),
            root: root.to_path_buf(),
            php_line: line.to_owned(),
            rewrite: crate::site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https: false,
            node: None,
            startup: None,
        }
    }

    /// D11's order in `sh`: the nearest `.php-version` of the user (an
    /// exact version names its line; another owner's or a link is passed
    /// over, and the caller's PATH cannot change who owns it; one that
    /// names no version is an error naming it), then the deepest site, then
    /// the newest line; a line not installed or without its ini is an
    /// error naming the fix. Arguments arrive intact after `-c`, and
    /// `PHPRC` names the same ini.
    #[test]
    fn php_runs_the_line_of_the_folder() {
        let (root, paths) = profile("launchers-php");
        let php84 = plant(&paths, "php", "8.4.12-ck1", &["php"]);
        let php85 = plant(&paths, "php", "8.5.13-20261227-01", &["php"]);
        let ini84 = ini(&paths, "8.4");
        let ini85 = ini(&paths, "8.5");
        let projects = root.path().join("projects");
        let app = projects.join("app");
        let nested = app.join("src").join("lib");
        let outside = root.path().join("outside");
        for dir in [&nested, &outside] {
            fs::create_dir_all(dir).unwrap();
        }
        site::save(
            &paths,
            &[site("projects", &projects, "8.3"), site("app", &app, "8.4")],
        )
        .unwrap();
        write_scripts(&paths).unwrap();
        let php = script(&paths, "php");
        let run = |cwd: &Path, path: &str| run_in(&php, cwd, path, &["a b", "--", "it's"]);

        // The newest line, with the arguments intact and PHPRC set.
        let out = run(&outside, SYSTEM_PATH);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            stdout(&out),
            format!(
                "ran php php\nPHPRC={0}\n<-c>\n<{0}>\n<a b>\n<-->\n<it's>\n",
                ini85.display()
            )
        );
        // The deepest site, from a folder below it.
        let out = run(&nested, SYSTEM_PATH);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
        // The site around it is on a line that is not installed.
        let out = run(&projects, SYSTEM_PATH);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            stderr(&out).contains("PHP 8.3 (from the site projects) is not installed"),
            "{out:?}"
        );

        // A version file wins over the newest line; 8.4.12 is the 8.4 line.
        let file = outside.join(".php-version");
        fs::write(&file, "  8.4.12  \n# a comment\n").unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
        // A fake `id` first on the caller's PATH is never run.
        let other = root.path().join("other-user");
        executable(&other.join("id"), "#!/bin/sh\necho 4242\n");
        let out = run(&outside, &format!("{}:{SYSTEM_PATH}", other.display()));
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
        // Owned by someone else (as the helpers' `id -u` says), it is
        // passed over.
        let helpers = root.path().join("helpers");
        fs::create_dir(&helpers).unwrap();
        for tool in ["tr", "ls", "awk", "dd", "sed"] {
            let real = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(tool))
                .find(|path| path.exists())
                .unwrap();
            symlink(real, helpers.join(tool)).unwrap();
        }
        executable(&helpers.join("id"), "#!/bin/sh\necho 4242\n");
        let lines = [
            PhpTarget {
                line: "8.4".to_owned(),
                program: config::php_program(&php84),
                ini: ini84.clone(),
            },
            PhpTarget {
                line: "8.5".to_owned(),
                program: config::php_program(&php85),
                ini: ini85.clone(),
            },
        ];
        let resolver = Resolver {
            lines: &lines,
            sites: &[],
            helper_path: helpers.to_str().unwrap(),
        };
        let other_owner = root.path().join("other-owner-php");
        executable(&other_owner, &resolver.php().unwrap());
        let out = run_in(&other_owner, &outside, SYSTEM_PATH, &[]);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini85.display())),
            "{out:?}"
        );
        // A link named .php-version is passed over, whatever it points at.
        fs::remove_file(&file).unwrap();
        let target = root.path().join("version-target");
        fs::write(&target, "8.4\n").unwrap();
        symlink(&target, &file).unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini85.display())),
            "{out:?}"
        );
        fs::remove_file(&file).unwrap();
        // A file that names no version is an error naming it.
        fs::write(&file, "latest\n").unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stdout(&out).is_empty());
        assert!(
            stderr(&out).contains(&format!("{} does not name a PHP version", file.display())),
            "{out:?}"
        );
        fs::write(&file, "8.2\n").unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert!(
            stderr(&out).contains(&format!(
                "PHP 8.2 (from {}) is not installed",
                file.display()
            )),
            "{out:?}"
        );
        fs::remove_file(&file).unwrap();

        // A missing ini asks for a start first.
        fs::remove_file(&ini85).unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stderr(&out).contains("do not exist yet"), "{out:?}");
    }

    /// The accept and refuse tables of D38's guard, run through the script;
    /// what runs gets `PHPRC`, so a PHP Composer starts keeps the ini.
    #[test]
    fn composer_refuses_self_update_however_composer_would_read_it() {
        let (root, paths) = profile("launchers-composer");
        plant(&paths, "php", "8.5.13-ck3", &["php"]);
        let ini85 = ini(&paths, "8.5");
        let composer = plant(&paths, "composer", "2.11.4-ck1", &[]);
        let phar = composer.join("bin").join("composer.phar");
        fs::write(&phar, "phar").unwrap();
        write_scripts(&paths).unwrap();
        let script = script(&paths, "composer");
        let run = |args: &[&str]| run_in(&script, root.path(), SYSTEM_PATH, args);

        for args in [
            &["self-update"][..],
            &["selfupdate"],
            &["sel"],
            &["SELF-UP", "--rollback"],
            &["-n", "self-update"],
            &["-d", "/tmp/x", "self-update"],
            &["--working-dir", "/tmp/x", "self"],
            &["--working-dir=/tmp/x", "self-update"],
            &["-vd", "/tmp/x", "selfupdate"],
            &["-d/tmp/abcd", "self-update"],
            &["global", "self-update"],
            &["g", "selfupdate"],
            &["-n", "GLOB", "-v", "self"],
            &["--", "self-update"],
        ] {
            let out = run(args);
            assert_eq!(out.status.code(), Some(1), "{args:?} {out:?}");
            assert!(stdout(&out).is_empty(), "{args:?}");
            assert!(
                stderr(&out).contains("update Composer from CK Dev"),
                "{args:?}"
            );
        }
        for args in [
            &["install"][..],
            &["se"],
            &["search", "self-update"],
            &["-d", "self-update", "install"],
            &["-vd", "self-update", "install"],
            &["-", "install"],
            &["global", "require", "vendor/package"],
            &["global"],
            &["require", "vendor/selfupdate"],
            &["--version"],
            &[],
        ] {
            let out = run(args);
            assert!(out.status.success(), "{args:?} {out:?}");
            let mut expected = format!(
                "ran php php\nPHPRC={0}\n<-c>\n<{0}>\n<{1}>\n",
                ini85.display(),
                phar.display()
            );
            for arg in args {
                expected.push_str(&format!("<{arg}>\n"));
            }
            assert_eq!(stdout(&out), expected, "{args:?}");
        }
    }

    /// The MySQL clients read our option file first only when the user
    /// targets nothing: not when an argument names the option files or a
    /// login path, or a host, port, socket, protocol or DNS SRV name as
    /// MySQL reads options, or the environment names one (the option file
    /// is written before the scripts); `mysql_config_editor` runs plain; a client
    /// the runtime lacks gets no launcher. Both Valkey names run
    /// `valkey-cli` on our port unless a `-h`, `-p`, `-s` or `-u` comes
    /// before the command.
    #[test]
    fn mysql_and_valkey_clients_reach_our_servers() {
        let (root, paths) = profile("launchers-clients");
        plant(
            &paths,
            "mysql",
            "8.4.13.1-ck1",
            &["mysql", "mysqldump", "mysql_config_editor"],
        );
        plant(
            &paths,
            "valkey",
            "9.2.2-ck1",
            &["valkey-cli", "valkey-server"],
        );
        write_scripts(&paths).unwrap();
        let cnf = paths.launchers_dir().join("mysql-client.cnf");
        let run_env = |tool: &str, args: &[&str], env: &[(&str, &str)]| {
            let _guard = spawn_guard();
            let out = Command::new(script(&paths, tool))
                .args(args)
                .current_dir(root.path())
                .env_clear()
                .env("PATH", SYSTEM_PATH)
                .envs(env.iter().copied())
                .output()
                .unwrap();
            stdout(&out)
        };
        let run = |tool: &str, args: &[&str]| run_env(tool, args, &[]);
        let plain = |program: &str, args: &[&str]| {
            let mut text = format!("ran {program}\nPHPRC=unset\n");
            for arg in args {
                text.push_str(&format!("<{arg}>\n"));
            }
            text
        };
        let extra = format!("<--defaults-extra-file={}>\n", cnf.display());

        assert_eq!(
            run("mysql", &["-e", "select 1"]),
            format!("ran mysql mysql\nPHPRC=unset\n{extra}<-e>\n<select 1>\n")
        );
        assert_eq!(
            run("mysqldump", &["db"]),
            format!("ran mysql mysqldump\nPHPRC=unset\n{extra}<db>\n")
        );
        // A password (`-p`) and an argument after `--` target nothing.
        assert_eq!(
            run("mysql", &["-psecret", "--", "-hx"]),
            format!("ran mysql mysql\nPHPRC=unset\n{extra}<-psecret>\n<-->\n<-hx>\n")
        );
        // A value-taking short option takes the rest of its word, or the
        // next argument; long names count only whole.
        let ours = |program: &str, args: &[&str]| {
            let mut text = format!("ran {program}\nPHPRC=unset\n{extra}");
            for arg in args {
                text.push_str(&format!("<{arg}>\n"));
            }
            text
        };
        for args in [
            &["-pSecret"][..],
            &["-uhenry"],
            &["-Dshop"],
            &["-eh"],
            &["-e", "-hx"],
            &["-u", "-h"],
            &["-A", "--html", "--prompt=x"],
            &["--hostname=x"],
        ] {
            assert_eq!(run("mysql", args), ours("mysql mysql", args), "{args:?}");
        }
        assert_eq!(
            run("mysqldump", &["-w", "h", "db"]),
            ours("mysql mysqldump", &["-w", "h", "db"])
        );
        for args in [
            &["--no-defaults", "-e", "x"][..],
            &["-Ah", "db"],
            &["-vP", "3307"],
            &["-p", "-hdb"],
            &["--loose-host=db"],
            &["--loose_skip-host"],
            &["--dns_srv_name=x"],
            &["--login-path=x"],
            &["-e", "x", "--defaults-file=/x.cnf"],
            &["--defaults-file=/x.cnf", "-e", "x"],
            &["--defaults-extra-file=/y", "-e", "x"],
            &["-h", "db"],
            &["-hdb"],
            &["--host=db"],
            &["--host", "db"],
            &["-e", "x", "-h", "db"],
            &["-P", "3306"],
            &["-P3306"],
            &["--port=3306"],
            &["--port", "3306"],
            &["-S", "/s.sock"],
            &["-S/s.sock"],
            &["--socket=/s.sock"],
            &["--socket", "/s.sock"],
            &["--protocol=TCP"],
            &["--protocol", "TCP"],
        ] {
            assert_eq!(run("mysql", args), plain("mysql mysql", args), "{args:?}");
        }
        // `-e` takes a value in `mysql`, but not in `mysqldump`.
        assert_eq!(
            run("mysqldump", &["-eh", "db"]),
            plain("mysql mysqldump", &["-eh", "db"])
        );
        for name in ["MYSQL_HOST", "MYSQL_TCP_PORT", "MYSQL_UNIX_PORT"] {
            assert_eq!(
                run_env("mysqldump", &["db"], &[(name, "x")]),
                plain("mysql mysqldump", &["db"]),
                "{name}"
            );
        }
        assert_eq!(
            run("mysql_config_editor", &["print"]),
            plain("mysql mysql_config_editor", &["print"])
        );
        assert!(!script(&paths, "mysqlslap").exists());

        // The socket alone: no port to pair with a host from ~/.my.cnf.
        let text = fs::read_to_string(&cnf).unwrap();
        let socket = paths.run_dir().join("mysql.sock");
        assert!(
            text.contains(&format!("[client]\nsocket = \"{}\"\n", socket.display())),
            "{text}"
        );
        assert!(!text.contains("port ="), "{text}");
        assert!(text.contains("\n[mysqldump]\nuser = root\n"), "{text}");
        assert!(!text.contains("[mysql_config_editor]"), "{text}");
        let mode = fs::metadata(&cnf).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // The option file is written before the scripts that name it.
        fs::remove_file(&cnf).unwrap();
        fs::remove_file(script(&paths, "mysql")).unwrap();
        fs::create_dir(script(&paths, "mysql")).unwrap();
        assert!(write_scripts(&paths).is_err());
        assert!(cnf.is_file());
        fs::remove_dir(script(&paths, "mysql")).unwrap();
        write_scripts(&paths).unwrap();
        for (tool, runtime) in TOOLS {
            if runtime == "mysql" && tool != "mysql_config_editor" {
                assert!(mysql_short_values(tool).is_some(), "{tool}");
            }
        }

        for tool in ["valkey-cli", "redis-cli"] {
            assert_eq!(
                run(tool, &["ping"]),
                plain("valkey valkey-cli", &["-p", "16379", "ping"]),
                "{tool}"
            );
        }
        // Options and their values come first; the command and its
        // arguments, even one spelled `-h`, never count.
        for args in [
            &["-n", "2", "get", "k"][..],
            &["set", "k", "-h"],
            &["--raw", "-n", "2", "set", "-p", "v"],
        ] {
            let mut ours = vec!["-p", "16379"];
            ours.extend_from_slice(args);
            assert_eq!(
                run("valkey-cli", args),
                plain("valkey valkey-cli", &ours[..]),
                "{args:?}"
            );
        }
        for args in [
            &["-h", "remote", "ping"][..],
            &["-a", "secret", "-h", "remote", "ping"],
            &["-p", "7000", "ping"],
            &["-s", "/v.sock", "ping"],
            &["-u", "valkey://remote:7000", "ping"],
            &["--raw", "-u", "valkey://remote"],
        ] {
            assert_eq!(
                run("redis-cli", args),
                plain("valkey valkey-cli", args),
                "{args:?}"
            );
        }
    }

    /// The PostgreSQL clients get our server (the private socket folder as
    /// `--host=`, the port as `--port=` and `--username=postgres`, before
    /// the user's arguments, never in the environment) only when nothing is
    /// targeted: a plain database keeps it; a host, port, service or
    /// connection string (as a database value or `psql`'s operand) adds
    /// nothing; `-U`, `PGUSER` or `psql`'s user operand keeps our server with
    /// that user. Option values are never read as targets.
    #[test]
    fn postgresql_clients_reach_our_server_unless_targeted() {
        let (root, paths) = profile("launchers-postgresql");
        let tools: Vec<&str> = TOOLS
            .iter()
            .filter(|(_, runtime)| *runtime == "postgresql")
            .map(|(tool, _)| *tool)
            .collect();
        let dir = plant(&paths, "postgresql", "18.7-20261230-01", &[]);
        for tool in &tools {
            executable(
                &dir.join("bin").join(tool),
                &format!(
                    "#!/bin/sh\nprintf 'ran {tool} %s %s %s' \"${{PGHOST-unset}}\" \
                     \"${{PGPORT-unset}}\" \"${{PGUSER-unset}}\"\n\
                     for arg; do printf ' <%s>' \"$arg\"; done\necho\n"
                ),
            );
        }
        write_scripts(&paths).unwrap();
        for tool in &tools {
            assert!(postgresql_options(tool).is_some(), "{tool}");
            assert!(script(&paths, tool).is_file(), "{tool}");
        }
        let run_env = |tool: &str, args: &[&str], env: &[(&str, &str)]| {
            let _guard = spawn_guard();
            let out = Command::new(script(&paths, tool))
                .args(args)
                .current_dir(root.path())
                .env_clear()
                .env("PATH", SYSTEM_PATH)
                .envs(env.iter().copied())
                .output()
                .unwrap();
            stdout(&out)
        };
        let socket = paths.run_dir().display().to_string();
        let words = |args: &[&str]| -> String { args.iter().map(|a| format!(" <{a}>")).collect() };
        let server = format!(" <--host={socket}> <--port=15432>");
        let ran = |tool: &str, env_user: &str, added: &str, args: &[&str]| {
            format!("ran {tool} unset unset {env_user}{added}{}\n", words(args))
        };
        let ours = |tool: &str, args: &[&str]| {
            ran(
                tool,
                "unset",
                &format!("{server} <--username=postgres>"),
                args,
            )
        };
        let plain = |tool: &str, args: &[&str]| ran(tool, "unset", "", args);
        let user = |tool: &str, args: &[&str]| ran(tool, "unset", &server, args);

        for (tool, args) in [
            ("psql", &[][..]),
            ("psql", &["shop"]),
            ("psql", &["-d", "shop"]),
            ("psql", &["-dshop"]),
            ("psql", &["--dbname=shop", "-X"]),
            ("psql", &["--db", "shop"]),
            ("psql", &["-c", "select a=1", "-v", "x=y", "--set=y=z"]),
            ("psql", &["-Xc", "host=x"]),
            ("psql", &["-f", "-h", "shop"]),
            ("psql", &["--", "shop"]),
            ("pg_dump", &["shop"]),
            ("pg_dump", &["-d", "shop", "other"]),
            ("pg_dumpall", &["-l", "postgres"]),
            ("pg_restore", &["-d", "shop", "dump=1.sql"]),
            ("createdb", &["shop", "a=b"]),
            ("createdb", &["-T", "template0", "shop"]),
            ("dropdb", &["--maintenance-db=postgres", "shop"]),
            ("createuser", &["-d", "-c", "5", "bob"]),
            ("dropuser", &["bob"]),
            ("pg_isready", &["-t", "3"]),
        ] {
            assert_eq!(
                run_env(tool, args, &[]),
                ours(tool, args),
                "{tool} {args:?}"
            );
        }
        for (tool, args) in [
            ("psql", &["-h", "db"][..]),
            ("psql", &["-hdb"]),
            ("psql", &["--host=db"]),
            ("psql", &["--host", "db"]),
            ("psql", &["--hos=db"]),
            ("psql", &["shop", "-p", "5432"]),
            ("psql", &["-Xp5432"]),
            ("psql", &["--port=5432"]),
            ("psql", &["host=db dbname=shop"]),
            ("psql", &["postgresql://db/shop"]),
            ("psql", &["postgres://db/shop"]),
            ("psql", &["--", "service=dev"]),
            ("psql", &["-d", "service=dev"]),
            ("psql", &["-Xdservice=dev"]),
            ("psql", &["--dbname=postgresql://db/shop"]),
            ("pg_dump", &["-d", "host=db"]),
            ("pg_dump", &["host=db"]),
            ("pg_dumpall", &["-l", "host=db"]),
            ("pg_dumpall", &["--database=host=db"]),
            ("pg_restore", &["--dbname", "host=db", "dump.sql"]),
            ("createdb", &["--maintenance-db", "host=db", "shop"]),
            ("createdb", &["--maint=host=db", "shop"]),
            ("dropdb", &["-p", "5432", "shop"]),
            ("createuser", &["-h", "db", "bob"]),
            ("dropuser", &["--port=5432", "bob"]),
            ("pg_isready", &["-d", "postgresql://db"]),
        ] {
            assert_eq!(
                run_env(tool, args, &[]),
                plain(tool, args),
                "{tool} {args:?}"
            );
        }
        // Help and version as the first argument, the only place every tool
        // but psql reads them, run with nothing added.
        for tool in &tools {
            for flag in ["--help", "--version", "-V", "-?"] {
                assert_eq!(
                    run_env(tool, &[flag], &[]),
                    plain(tool, &[flag]),
                    "{tool} {flag}"
                );
            }
        }
        // Set at all, even empty, is the user's target.
        for (name, expected) in [
            ("PGHOST", "ran psql  unset unset\n"),
            ("PGHOSTADDR", "ran psql unset unset unset\n"),
            ("PGPORT", "ran psql unset  unset\n"),
            ("PGSERVICE", "ran psql unset unset unset\n"),
        ] {
            assert_eq!(run_env("psql", &[], &[(name, "")]), expected, "{name}");
        }
        for args in [
            &["-U", "bob"][..],
            &["-Ubob"],
            &["--username=bob"],
            &["--user", "bob"],
            &["-XUbob", "shop"],
            // psql reads the operand after the database as the user.
            &["shop", "bob"],
            &["-d", "shop", "bob"],
            &["bob", "--dbname=shop"],
            &["--", "shop", "bob"],
        ] {
            assert_eq!(run_env("psql", args, &[]), user("psql", args), "{args:?}");
        }
        for env_user in ["bob", ""] {
            assert_eq!(
                run_env("psql", &[], &[("PGUSER", env_user)]),
                ran("psql", env_user, &server, &[]),
                "{env_user:?}"
            );
        }
        // `-d` takes no value in createuser, and `-l` none in psql.
        assert_eq!(
            run_env("createuser", &["-d", "host=db"], &[]),
            ours("createuser", &["-d", "host=db"])
        );
        assert_eq!(
            run_env("psql", &["-l", "host=db"], &[]),
            plain("psql", &["-l", "host=db"])
        );

        // TCP when the socket folder's path is too long for a socket, or
        // holds a ',' (libpq's host list separator).
        assert_eq!(postgresql_host(&paths, 15432).unwrap(), socket);
        for odd in ["a,b".to_owned(), "x".repeat(120)] {
            let odd = Paths {
                data: root.path().join(odd),
                ..paths.clone()
            };
            assert_eq!(postgresql_host(&odd, 15432).unwrap(), "127.0.0.1");
        }
    }

    /// The fallback of an older version's shim, as it runs once `/usr/bin/ck`
    /// is gone.
    fn legacy_shim(tool: &str, own_dir: &Path) -> String {
        format!(
            "#!/bin/sh\n{LEGACY_MARKER}\nck='/nowhere/ck'\n\
             if [ -x \"$ck\" ]; then\n\texec \"$ck\" exec {tool} -- \"$@\"\nfi\n\
             marker='{LEGACY_MARKER}'\nself='{}'\nset -f\nIFS=:\n\
             for dir in $PATH; do\n\
             \tcase $dir in /*) ;; *) continue ;; esac\n\
             \t[ \"$dir\" = \"$self\" ] && continue\n\
             \tcandidate=$dir/{tool}\n\
             \t{{ [ -f \"$candidate\" ] && [ -x \"$candidate\" ]; }} || continue\n\
             \tline2=\n\
             \t{{ IFS= read -r line1 && IFS= read -r line2; }} 2>/dev/null <\"$candidate\"\n\
             \t[ \"$line2\" = \"$marker\" ] && continue\n\
             \texec \"$candidate\" \"$@\"\ndone\nexit 127\n",
            own_dir.display()
        )
    }

    /// With its script the stub hands every argument over. Without it, the
    /// walk skips its own folder (also with a trailing slash), relative
    /// entries and an old shim's folder, and runs the next real tool, or
    /// exits 127. An old shim and a stub on the same PATH never call each
    /// other in a loop.
    #[test]
    fn the_stub_runs_the_script_or_falls_through_to_the_next_real_tool() {
        let root = TempDir::new("launchers-stub");
        let own = root.path().join("own");
        let old = root.path().join("old");
        let real = root.path().join("real");
        for dir in [&own, &old, &real] {
            fs::create_dir(dir).unwrap();
        }
        let target = root.path().join("scripts").join("php");
        executable(&target, &fake("script"));
        executable(&own.join("php"), &stub("php", &target, &own).unwrap());
        executable(&old.join("php"), &legacy_shim("php", &old));
        let stub_file = own.join("php");
        let args = ["a b", "--", "it's"];

        let out = run_in(&stub_file, root.path(), "/usr/bin:/bin", &args);
        assert_eq!(
            stdout(&out),
            "ran script\nPHPRC=unset\n<a b>\n<-->\n<it's>\n"
        );

        fs::remove_file(&target).unwrap();
        let ours_only = format!("{0}:{0}/:.:{1}", own.display(), old.display());
        let out = run_in(&stub_file, root.path(), &ours_only, &args);
        assert_eq!(out.status.code(), Some(127), "{out:?}");
        assert!(stdout(&out).is_empty());
        // The old shim, run first, hands over to the stub, which skips it.
        let out = run_in(&old.join("php"), root.path(), &ours_only, &args);
        assert_eq!(out.status.code(), Some(127), "{out:?}");

        executable(&real.join("php"), &fake("real"));
        let with_real = format!("{ours_only}:{}", real.display());
        let out = run_in(&stub_file, root.path(), &with_real, &args);
        assert_eq!(stdout(&out), "ran real\nPHPRC=unset\n<a b>\n<-->\n<it's>\n");
        let out = run_in(&old.join("php"), root.path(), &with_real, &args);
        assert!(stdout(&out).starts_with("ran real\n"), "{out:?}");
    }

    fn states(status: &Status) -> Vec<(&'static str, ToolState)> {
        status
            .tools
            .iter()
            .filter(|tool| ["php", "composer", "mysql"].contains(&tool.tool))
            .map(|tool| (tool.tool, tool.state))
            .collect()
    }

    /// Stubs only for installed runtimes; a foreign file is left byte for
    /// byte; an old shim is replaced; a runtime that goes takes its stub
    /// along; a stored off removes ours and stays off, also when the
    /// scripts then fail to write; the older session folder goes; a linked
    /// folder is refused while on, reported, and holds nothing of ours
    /// while off.
    #[test]
    fn reconcile_writes_stubs_for_installed_runtimes_only() {
        let (root, paths) = profile("launchers-reconcile");
        let dir = bin_dir(&paths.home);
        let session = paths.data.join("shims");
        fs::create_dir_all(&session).unwrap();
        fs::write(session.join("php"), "old").unwrap();
        let php = plant(&paths, "php", "8.5.13-ck3", &["php"]);
        let reconcile = || reconcile_in(BuildKind::Debug, &paths).unwrap();

        let status = reconcile();
        assert!(status.enabled);
        assert_eq!(
            states(&status),
            [
                ("php", ToolState::Ours),
                ("composer", ToolState::NotInstalled),
                ("mysql", ToolState::NotInstalled)
            ]
        );
        assert!(!dir.join("composer").exists());
        assert!(!session.exists());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&paths.home.join(".local")), 0o700);
        assert_eq!(mode(&dir.join("php")), 0o755);

        // A file of the user's stays; an old shim becomes our stub.
        plant(&paths, "composer", "2.11.4-ck1", &[]);
        let foreign = "#!/bin/sh\nexec /usr/bin/composer \"$@\"\n";
        fs::write(dir.join("composer"), foreign).unwrap();
        fs::write(
            dir.join("php"),
            format!("#!/bin/sh\n{LEGACY_MARKER}\nexec /usr/bin/ck exec php -- \"$@\"\n"),
        )
        .unwrap();
        let status = reconcile();
        assert_eq!(
            states(&status),
            [
                ("php", ToolState::Ours),
                ("composer", ToolState::Foreign),
                ("mysql", ToolState::NotInstalled)
            ]
        );
        assert_eq!(fs::read_to_string(dir.join("composer")).unwrap(), foreign);
        assert!(
            fs::read_to_string(dir.join("php"))
                .unwrap()
                .contains(MARKER)
        );

        // PHP goes: so does its stub.
        fs::remove_dir_all(&php).unwrap();
        assert_eq!(states(&reconcile())[0], ("php", ToolState::NotInstalled));
        assert!(!dir.join("php").exists());

        // Off is stored, removes ours, and a later reconcile keeps it off.
        plant(&paths, "php", "8.5.13-ck3", &["php"]);
        reconcile();
        assert!(dir.join("php").exists());
        let status = set_enabled(&paths, false).unwrap();
        assert!(!status.enabled);
        assert!(!settings::load(&paths).unwrap().terminal_commands);
        assert!(!dir.join("php").exists());
        reconcile();
        assert!(!dir.join("php").exists());
        assert_eq!(fs::read_to_string(dir.join("composer")).unwrap(), foreign);
        assert!(set_enabled(&paths, true).unwrap().enabled);
        assert!(dir.join("php").exists());

        // Off removes ours even when writing the scripts then fails (the
        // enter script cannot replace a folder).
        let enter = paths.launchers_dir().join("enter");
        fs::remove_file(&enter).unwrap();
        fs::create_dir(&enter).unwrap();
        settings::update(&paths, |stored| stored.terminal_commands = false).unwrap();
        assert!(reconcile_in(BuildKind::Debug, &paths).is_err());
        assert!(!dir.join("php").exists());
        fs::remove_dir(&enter).unwrap();
        assert!(set_enabled(&paths, true).unwrap().enabled);
        assert!(dir.join("php").exists());

        // A linked `~/.local/bin` is refused, and nothing is written
        // through it.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::rename(&dir, root.path().join("moved-bin")).unwrap();
        symlink(&elsewhere, &dir).unwrap();
        assert!(reconcile_in(BuildKind::Debug, &paths).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        let status = status_with(&paths, true, None).unwrap();
        assert_eq!(status.problem, Some(Problem::BinDirLinked));
        // Off finds nothing of ours behind the link, and is no failure.
        settings::update(&paths, |stored| stored.terminal_commands = false).unwrap();
        let status = reconcile_in(BuildKind::Debug, &paths).unwrap();
        assert!(!status.enabled);
        assert_eq!(status.problem, Some(Problem::BinDirLinked));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        fs::remove_file(&dir).unwrap();
        assert_eq!(status_with(&paths, false, None).unwrap().problem, None);
    }

    /// A debug build in the standard profile never writes `~/.local/bin`,
    /// but still writes and removes its own data-folder scripts.
    #[test]
    fn a_debug_build_in_the_standard_profile_leaves_the_bin_folder_alone() {
        assert!(may_change(BuildKind::Debug, Profile::Standard).is_err());
        assert!(may_change(BuildKind::Debug, Profile::Isolated).is_ok());
        assert!(may_change(BuildKind::Release, Profile::Standard).is_ok());

        let (_root, isolated) = profile("launchers-standard");
        let paths = Paths {
            profile: Profile::Standard,
            ..isolated
        };
        plant(&paths, "php", "8.5.13-ck3", &["php"]);
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        assert!(!paths.home.join(".local").exists());
        assert!(script(&paths, "php").exists());
        assert!(remove_all_in(BuildKind::Debug, &paths).unwrap());
        assert!(!paths.launchers_dir().exists());
    }

    /// A stub swapped for another file after the inspection is no longer
    /// the file judged ours, even with the same bytes.
    #[test]
    fn a_stub_replaced_after_inspection_is_not_the_one_judged_ours() {
        let root = TempDir::new("launchers-identity");
        let file = root.path().join("php");
        executable(
            &file,
            &stub("php", Path::new("/x/php"), root.path()).unwrap(),
        );
        let Found::Ours(id) = find(&file).unwrap() else {
            panic!("the new stub is not ours");
        };
        assert!(still_same(&file, id));
        let copy = root.path().join("copy");
        fs::copy(&file, &copy).unwrap();
        fs::rename(&copy, &file).unwrap();
        assert!(!still_same(&file, id));
        // Our marker under another first line is not ours.
        fs::write(&file, format!("#!/bin/bash\n{MARKER}\n")).unwrap();
        assert!(matches!(find(&file).unwrap(), Found::Foreign));
    }

    /// Another program before our stub on PATH is named; one after it, or
    /// with the folder not on PATH, is not.
    #[test]
    fn another_tool_first_on_path_is_named() {
        let (root, paths) = profile("launchers-first");
        plant(&paths, "php", "8.5.13-ck3", &["php"]);
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        let dir = bin_dir(&paths.home);
        let other = root.path().join("other");
        executable(&other.join("php"), "#!/bin/sh\n");
        let path = |entries: &[&Path]| std::env::join_paths(entries).unwrap();

        let before = path(&[other.as_path(), dir.as_path()]);
        let status = status_with(&paths, true, Some(before.as_os_str())).unwrap();
        assert!(status.dir_on_path);
        assert_eq!(
            status.first_on_path,
            [FirstOnPath {
                tool: "php",
                path: other.join("php")
            }]
        );
        let after = path(&[dir.as_path(), other.as_path()]);
        let status = status_with(&paths, true, Some(after.as_os_str())).unwrap();
        assert!(status.first_on_path.is_empty());
        let without = path(&[other.as_path()]);
        let status = status_with(&paths, true, Some(without.as_os_str())).unwrap();
        assert!(!status.dir_on_path);
        assert!(status.first_on_path.is_empty());
        assert!(
            status_with(&paths, false, Some(before.as_os_str()))
                .unwrap()
                .first_on_path
                .is_empty()
        );
        assert!(
            status_with(&paths, true, Some(OsStr::new("")))
                .unwrap()
                .first_on_path
                .is_empty()
        );
    }

    /// A fake `node` that says which one ran, the global npmrc it was
    /// handed, its PATH and each argument.
    fn fake_node(tag: &str) -> String {
        format!(
            "#!/bin/sh\nprintf 'ran {tag}\\n'\n\
             printf 'GLOBALCONFIG=%s\\n' \"${{NPM_CONFIG_GLOBALCONFIG-unset}}\"\n\
             printf 'PATH=%s\\n' \"${{PATH-unset}}\"\n\
             for arg; do printf '<%s>\\n' \"$arg\"; done\n"
        )
    }

    /// Plants a Node version folder: a fake `bin/node`, npm's two
    /// scripts, and corepack's when `corepack`.
    fn plant_node(paths: &Paths, version: &str, corepack: bool) -> PathBuf {
        let major = version.split('.').next().unwrap();
        let dir = plant(paths, "node", version, &[]);
        executable(
            &dir.join("bin").join("node"),
            &fake_node(&format!("node {major}")),
        );
        let mut mains = vec!["npm/bin/npm-cli.js", "npm/bin/npx-cli.js"];
        if corepack {
            mains.push("corepack/dist/corepack.js");
        }
        for main in mains {
            let file = dir.join("lib").join("node_modules").join(main);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        dir
    }

    /// The order of the module notes in `sh`, run with the caller's PATH
    /// holding no `node` (this machine may have one in `/usr/bin`): the
    /// nearest version file in its forms (`.nvmrc` first in one folder, the
    /// nearest folder first; another owner's or a link passed over; one
    /// that names no version, or a major not installed, an error naming
    /// it), then the deepest site, then the newest major. `npm` runs
    /// npm's script on the chosen major with its `bin` and global folder
    /// first on PATH and the global npmrc exported only while the user set
    /// none; a major without corepack says so.
    #[test]
    fn node_runs_the_major_of_the_folder() {
        let (root, paths) = profile("launchers-node");
        let node16 = plant_node(&paths, "16.20.2-20261230-01", true);
        let node22 = plant_node(&paths, "22.24.0-20261230-01", true);
        let node26 = plant_node(&paths, "26.15.1-20261230-01", false);
        let projects = root.path().join("projects");
        let site16 = projects.join("old app");
        let plain = site16.join("plain");
        let outside = root.path().join("outside");
        let nested = outside.join("a").join("b");
        let empty = root.path().join("empty-path");
        for dir in [&plain, &nested, &empty] {
            fs::create_dir_all(dir).unwrap();
        }
        let mut sited = site("oldapp", &site16, "8.5");
        sited.node = Some("16".to_owned());
        site::save(&paths, &[sited, site("plain", &plain, "8.5")]).unwrap();
        write_scripts(&paths).unwrap();
        for tool in ["node", "npm", "npx", "corepack"] {
            assert!(script(&paths, tool).is_file(), "{tool}");
        }
        let caller = empty.to_str().unwrap().to_owned();
        let run_env = |tool: &str, cwd: &Path, args: &[&str], env: &[(&str, &str)]| {
            let _guard = spawn_guard();
            Command::new(script(&paths, tool))
                .args(args)
                .current_dir(cwd)
                .env_clear()
                .env("PATH", &caller)
                .envs(env.iter().copied())
                .output()
                .unwrap()
        };
        let run = |cwd: &Path| run_env("node", cwd, &["-v"], &[]);
        let ran = |out: &Output| stdout(out).lines().next().unwrap_or("").to_owned();

        // No version file and no site: the newest major, the arguments
        // intact.
        let out = run(&outside);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(ran(&out), "ran node 26");
        assert!(stdout(&out).ends_with("<-v>\n"), "{out:?}");

        // The version file's forms.
        let nvmrc = outside.join(".nvmrc");
        for (text, major) in [
            ("16\n", "16"),
            ("v16.20.2\n", "16"),
            ("16.20\n", "16"),
            ("lts/gallium\n", "16"),
            ("LTS/Jod\r\n", "22"),
            ("# pinned\n  22  # the LTS\n", "22"),
            ("lts/*\n", "26"),
            ("node\n", "26"),
            ("latest\n", "26"),
        ] {
            fs::write(&nvmrc, text).unwrap();
            assert_eq!(ran(&run(&nested)), format!("ran node {major}"), "{text:?}");
        }
        // `.nvmrc` before `.node-version` in one folder; a nearer folder
        // first.
        fs::write(&nvmrc, "16\n").unwrap();
        fs::write(outside.join(".node-version"), "22\n").unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 16");
        fs::write(nested.join(".node-version"), "22\n").unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 22");
        fs::remove_file(nested.join(".node-version")).unwrap();
        fs::remove_file(outside.join(".node-version")).unwrap();
        // A major not installed, or a file that names none, is an error
        // naming the file and the fix, never another Node.
        fs::write(&nvmrc, "18\n").unwrap();
        let out = run(&nested);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stdout(&out).is_empty());
        assert_eq!(
            stderr(&out),
            format!(
                "node: Node 18 (from {}) is not installed: install it in CK Dev → Node\n",
                nvmrc.display()
            )
        );
        for text in ["lts/argon\n", "22.x\n", "\n", "v\n", "16.020\n"] {
            fs::write(&nvmrc, text).unwrap();
            let out = run(&nested);
            assert_eq!(out.status.code(), Some(1), "{text:?} {out:?}");
            assert!(
                stderr(&out).contains(&format!(
                    "{} does not name a Node version such as 22",
                    nvmrc.display()
                )),
                "{text:?} {out:?}"
            );
        }
        // A link named .nvmrc is passed over.
        fs::remove_file(&nvmrc).unwrap();
        let target = root.path().join("nvmrc-target");
        fs::write(&target, "16\n").unwrap();
        symlink(&target, &nvmrc).unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 26");
        fs::remove_file(&nvmrc).unwrap();
        // Owned by someone else (as the helpers' `id -u` says): passed
        // over, as `.php-version` is.
        fs::write(&nvmrc, "16\n").unwrap();
        let helpers = root.path().join("helpers");
        fs::create_dir(&helpers).unwrap();
        for tool in ["tr", "ls", "awk", "dd", "sed"] {
            let real = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(tool))
                .find(|path| path.exists())
                .unwrap();
            symlink(real, helpers.join(tool)).unwrap();
        }
        executable(&helpers.join("id"), "#!/bin/sh\necho 4242\n");
        let target = |major: &str, root: &Path| NodeTarget {
            major: major.to_owned(),
            root: root.to_path_buf(),
            prefix: paths.node_prefix_dir(major),
        };
        let majors = [target("16", &node16), target("26", &node26)];
        let resolver = NodeResolver {
            majors: &majors,
            sites: &[],
            helper_path: helpers.to_str().unwrap(),
            own_dir: &paths.launchers_dir().join("bin"),
        };
        let other_owner = root.path().join("other-owner-node");
        executable(&other_owner, &resolver.script("node").unwrap());
        let out = run_in(&other_owner, &nested, &caller, &[]);
        assert_eq!(ran(&out), "ran node 26", "{out:?}");
        fs::remove_file(&nvmrc).unwrap();
        // A ':' in a major's folders would split the PATH it is run with:
        // an error naming it, never a broken PATH.
        let odd = root.path().join("odd:data");
        let majors = [
            target("16", &node16),
            NodeTarget {
                major: "26".to_owned(),
                root: odd.join("node"),
                prefix: odd.join("prefix"),
            },
        ];
        let resolver = NodeResolver {
            majors: &majors,
            ..resolver
        };
        let colon = root.path().join("colon-node");
        executable(&colon, &resolver.script("node").unwrap());
        let out = run_in(&colon, &outside, &caller, &[]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(
            stderr(&out),
            format!(
                "node: Node 26 is in a folder whose path holds a ':', which PATH cannot \
                 carry: {}\n",
                odd.join("node").display()
            )
        );

        // The deepest site decides: its major, or none when it has no Node
        // choice.
        assert_eq!(ran(&run(&site16)), "ran node 16");
        assert_eq!(ran(&run(&plain)), "ran node 26");
        let out = run_env("npm", &site16, &[], &[]);
        assert!(
            stdout(&out).contains(&format!(
                "<{}>\n",
                node16.join("lib/node_modules/npm/bin/npm-cli.js").display()
            )),
            "{out:?}"
        );

        // npm: npm's script on the major, its bin and global folder first
        // on PATH, the global npmrc while the user set none.
        fs::write(&nvmrc, "22\n").unwrap();
        let prefix = paths.node_prefix_dir("22");
        let npmrc = prefix.join("etc").join("npmrc");
        let out = run_env("npm", &nested, &["install", "-g", "x y"], &[]);
        assert_eq!(
            stdout(&out),
            format!(
                "ran node 22\nGLOBALCONFIG={}\nPATH={}:{}:{caller}\n<{}>\n<install>\n<-g>\n<x y>\n",
                npmrc.display(),
                node22.join("bin").display(),
                prefix.join("bin").display(),
                node22.join("lib/node_modules/npm/bin/npm-cli.js").display()
            )
        );
        for name in [
            "NPM_CONFIG_PREFIX",
            "npm_config_prefix",
            "NPM_CONFIG_GLOBALCONFIG",
            "npm_config_globalconfig",
        ] {
            let out = run_env("npx", &nested, &[], &[(name, "")]);
            let expected = if name == "NPM_CONFIG_GLOBALCONFIG" {
                "GLOBALCONFIG=\n"
            } else {
                "GLOBALCONFIG=unset\n"
            };
            assert!(stdout(&out).contains(expected), "{name}: {out:?}");
            assert!(stdout(&out).contains("npx-cli.js>"), "{name}: {out:?}");
        }
        for sub in ["bin", "lib"] {
            assert!(prefix.join(sub).is_dir(), "{sub}");
        }
        let ours = npmrc_text(&prefix, "22", "").unwrap();
        assert_eq!(fs::read_to_string(&npmrc).unwrap(), ours);
        assert!(ours.ends_with(&format!("\nprefix=\"{}\"\n", prefix.display())));
        assert_eq!(npmrc_text(Path::new("/a/${HOME}/b"), "22", ""), None);
        // `npm config set -g` rewrites the file without our header: a
        // refresh keeps the user's lines and owns only the top-level prefix,
        // and a second refresh changes nothing.
        fs::write(
            &npmrc,
            format!(
                "prefix={}\nfund=false\n; mine\n\"prefix\" = /elsewhere\nprefix[]=/x\n\
                 [section]\nprefix=kept\n",
                prefix.display()
            ),
        )
        .unwrap();
        let kept = "fund=false\n; mine\n[section]\nprefix=kept\n";
        for _ in 0..2 {
            write_scripts(&paths).unwrap();
            assert_eq!(fs::read_to_string(&npmrc).unwrap(), format!("{ours}{kept}"));
        }
        assert_eq!(
            npmrc_text(Path::new("/a/${HOME}/b"), "22", &format!("{ours}{kept}")).as_deref(),
            Some(kept)
        );
        // A link in its place is not ours: neither it nor its target changes.
        let elsewhere = root.path().join("elsewhere-npmrc");
        fs::write(&elsewhere, "fund=false\n").unwrap();
        fs::remove_file(&npmrc).unwrap();
        symlink(&elsewhere, &npmrc).unwrap();
        write_scripts(&paths).unwrap();
        assert!(fs::symlink_metadata(&npmrc).unwrap().is_symlink());
        assert_eq!(fs::read_link(&npmrc).unwrap(), elsewhere);
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "fund=false\n");
        fs::remove_file(&npmrc).unwrap();
        write_scripts(&paths).unwrap();
        assert_eq!(fs::read_to_string(&npmrc).unwrap(), ours);

        // Node 26 ships no corepack: asked for, an error naming it, never
        // another major; with nothing asked for, the newest that ships it.
        fs::write(&nvmrc, "26\n").unwrap();
        let out = run_env("corepack", &nested, &["enable"], &[]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(stderr(&out), "corepack: Node 26 has no corepack\n");
        fs::remove_file(&nvmrc).unwrap();
        let out = run_env("corepack", &nested, &[], &[]);
        assert!(
            stdout(&out).starts_with(&format!("ran node 22\nGLOBALCONFIG={}\n", npmrc.display())),
            "{out:?}"
        );

        // `corepack enable` and `disable` put their links in the major's
        // global bin unless an install directory is given; nothing else
        // changes.
        let corepack_args = |args: &[&str]| {
            let out = run_env("corepack", &nested, args, &[]);
            assert!(out.status.success(), "{out:?}");
            stdout(&out)
                .lines()
                .filter(|line| line.starts_with('<') && !line.ends_with("corepack.js>"))
                .map(|line| line[1..line.len() - 1].to_owned())
                .collect::<Vec<_>>()
        };
        let global_bin = prefix.join("bin").display().to_string();
        assert_eq!(
            corepack_args(&["enable"]),
            ["enable", "--install-directory", &global_bin]
        );
        assert_eq!(
            corepack_args(&["disable", "yarn"]),
            ["disable", "--install-directory", &global_bin, "yarn"]
        );
        for args in [
            &["enable", "--install-directory", "/x"][..],
            &["enable", "pnpm", "--install-directory=/x"],
            &["prepare", "pnpm@9"],
            &["--version"],
        ] {
            assert_eq!(corepack_args(args), args, "{args:?}");
        }
    }

    /// With no version file and no site, each Node command hands over to
    /// the first program of its name on PATH after our stubs or the
    /// launcher folder, through the stub as a terminal
    /// runs it, with the caller's PATH and no npmrc of ours; with none, the
    /// newest installed major. Without a major that ships corepack there
    /// is no `corepack` command, and Node going takes the commands along.
    #[test]
    fn node_outside_a_project_is_the_machines_own() {
        let (root, paths) = profile("launchers-node-system");
        plant_node(&paths, "26.15.1-20261230-01", false);
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        let stubs = bin_dir(&paths.home);
        let ours = paths.launchers_dir().join("bin");
        for tool in ["node", "npm", "npx"] {
            assert!(stubs.join(tool).is_file(), "{tool}");
        }
        assert!(!ours.join("corepack").exists());
        assert!(!stubs.join("corepack").exists());
        let system = root.path().join("system");
        executable(&system.join("node"), &fake_node("system node"));
        let folder = root.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let caller = format!(
            "{}:{}:{}",
            stubs.display(),
            ours.display(),
            system.display()
        );

        let out = run_in(&stubs.join("node"), &folder, &caller, &["a b"]);
        assert_eq!(
            stdout(&out),
            format!("ran system node\nGLOBALCONFIG=unset\nPATH={caller}\n<a b>\n")
        );
        // No npm on PATH but ours: the newest major's.
        let out = run_in(&stubs.join("npm"), &folder, &caller, &[]);
        assert!(stdout(&out).starts_with("ran node 26\n"), "{out:?}");
        // A real program (an ELF, whose first lines the walk reads) is
        // handed over to as well.
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        symlink("/usr/bin/dash", real.join("npm")).unwrap();
        let with_real = format!("{caller}:{}", real.display());
        let out = run_in(
            &stubs.join("npm"),
            &folder,
            &with_real,
            &["-c", "echo real $0"],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            stdout(&out),
            format!("real {}\n", real.join("npm").display())
        );
        let out = run_in(
            &stubs.join("node"),
            &folder,
            &ours.display().to_string(),
            &[],
        );
        assert!(stdout(&out).starts_with("ran node 26\n"), "{out:?}");

        // Node goes: so do its commands and stubs.
        fs::remove_dir_all(paths.runtime_versions_dir(&RuntimeName::new("node").unwrap())).unwrap();
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        for tool in ["node", "npm", "npx"] {
            assert!(!stubs.join(tool).exists(), "{tool}");
            assert!(!ours.join(tool).exists(), "{tool}");
        }
        // The npm global folder stays.
        assert!(
            paths
                .node_prefix_dir("26")
                .join("etc")
                .join("npmrc")
                .is_file()
        );

        // Another manager's folder is reported by its existence alone.
        assert!(node_managers(&paths).is_empty());
        fs::create_dir_all(paths.home.join(".local/share/fnm")).unwrap();
        fs::create_dir(paths.home.join(".volta")).unwrap();
        assert_eq!(
            node_managers(&paths),
            [NodeManager::Fnm, NodeManager::Volta]
        );
    }

    /// Another manager's `node` shim that hands over to the next `node` on
    /// PATH past its own folder (as nodenv, asdf or mise do), by `exec`
    /// with PATH unchanged, never loops with ours: placed first, the walk
    /// passes it over and runs the program after ours; placed after ours,
    /// the chain comes back in the same process and our newest major
    /// runs. A `node` the machine's program starts as a child is handed
    /// over again. A stub without its script exits rather than loop.
    #[test]
    fn a_shim_that_hands_back_to_ours_never_loops() {
        let (root, paths) = profile("launchers-node-shim");
        plant_node(&paths, "26.15.1-20261230-01", false);
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        let stubs = bin_dir(&paths.home);
        let shims = root.path().join("shims");
        let shim = shims.join("node");
        executable(
            &shim,
            &format!(
                "#!/bin/sh\nself='{}'\nrest=$PATH:\nwhile [ -n \"$rest\" ]; do\n\
                 \tdir=${{rest%%:*}}\n\trest=${{rest#*:}}\n\
                 \t[ \"$dir\" = \"$self\" ] && continue\n\
                 \t[ -x \"$dir/node\" ] && exec \"$dir/node\" \"$@\"\ndone\nexit 127\n",
                shims.display()
            ),
        );
        let system = root.path().join("system");
        executable(
            &system.join("node"),
            "#!/bin/sh\nprintf 'ran system node\\n'\n\
             if [ \"${1-}\" = child ]; then node; printf 'back\\n'; fi\n",
        );
        let folder = root.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let shim_first = format!(
            "{}:{}:{}",
            shims.display(),
            stubs.display(),
            system.display()
        );
        let ours_first = format!(
            "{}:{}:{}",
            stubs.display(),
            shims.display(),
            system.display()
        );

        let out = run_bounded(&shim, &folder, &shim_first, &[]);
        assert_eq!(stdout(&out), "ran system node\n", "{out:?}");
        let out = run_bounded(&stubs.join("node"), &folder, &ours_first, &["-v"]);
        assert!(stdout(&out).starts_with("ran node 26\n"), "{out:?}");
        let out = run_bounded(&shim, &folder, &shim_first, &["child"]);
        assert_eq!(
            stdout(&out),
            "ran system node\nran system node\nback\n",
            "{out:?}"
        );
        // The machine's npm runs its node in the same process (as
        // `#!/usr/bin/env node` does): that is another tool, not a loop.
        executable(&system.join("npm"), "#!/bin/sh\nexec node \"$@\"\n");
        let plain = format!("{}:{}", stubs.display(), system.display());
        let out = run_bounded(&stubs.join("npm"), &folder, &plain, &[]);
        assert_eq!(stdout(&out), "ran system node\n", "{out:?}");
        // A shim that starts the next `node` as its child (a new pid each
        // time), after ours, is handed over to eight times, then our newest
        // major runs.
        let child_shims = root.path().join("child-shims");
        executable(
            &child_shims.join("node"),
            &format!(
                "#!/bin/sh\nprintf 'hop\\n' >&2\nself='{}'\nrest=$PATH:\n\
                 while [ -n \"$rest\" ]; do\n\
                 \tdir=${{rest%%:*}}\n\trest=${{rest#*:}}\n\
                 \t[ \"$dir\" = \"$self\" ] && continue\n\
                 \tif [ -x \"$dir/node\" ]; then \"$dir/node\" \"$@\"; exit $?; fi\n\
                 done\nexit 127\n",
                child_shims.display()
            ),
        );
        let ours_then_child = format!(
            "{}:{}:{}",
            stubs.display(),
            child_shims.display(),
            system.display()
        );
        let hops = "hop\n".repeat(8);
        let out = run_bounded(&stubs.join("node"), &folder, &ours_then_child, &["-v"]);
        assert!(stdout(&out).starts_with("ran node 26\n"), "{out:?}");
        assert_eq!(stderr(&out), hops, "{out:?}");

        fs::remove_file(paths.launchers_dir().join("bin").join("node")).unwrap();
        let out = run_bounded(&shim, &folder, &shim_first, &[]);
        assert_eq!(stdout(&out), "ran system node\n", "{out:?}");
        let out = run_bounded(&stubs.join("node"), &folder, &ours_first, &[]);
        assert_eq!(out.status.code(), Some(127), "{out:?}");
        assert_eq!(stderr(&out), "node: command not found\n");
        let out = run_bounded(&stubs.join("node"), &folder, &ours_then_child, &[]);
        assert_eq!(out.status.code(), Some(127), "{out:?}");
        assert_eq!(
            stderr(&out),
            format!("{hops}node: command not found\n"),
            "{out:?}"
        );
    }

    /// The enter script opens `$SHELL` (else `/bin/sh`) in the folder with
    /// the launcher folder first on PATH, and refuses a relative folder and
    /// a launcher folder whose path holds a `:`.
    #[test]
    fn the_enter_script_puts_the_launchers_first_on_path() {
        let (root, paths) = profile("launchers-enter");
        let enter = enter_script(&paths).unwrap();
        let shell = root.path().join("shell");
        executable(&shell, "#!/bin/sh\npwd\nprintf '%s\\n' \"$PATH\"\n");
        let folder = root.path().join("my site");
        fs::create_dir(&folder).unwrap();
        let run = |arg: &str| {
            let _guard = spawn_guard();
            Command::new("/bin/sh")
                .arg(&enter)
                .arg(arg)
                .env_clear()
                .env("PATH", SYSTEM_PATH)
                .env("SHELL", &shell)
                .output()
                .unwrap()
        };

        let out = run(folder.to_str().unwrap());
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            stdout(&out),
            format!(
                "{}\n{}:{SYSTEM_PATH}\n",
                folder.display(),
                paths.launchers_dir().join("bin").display()
            )
        );
        assert_eq!(run("relative").status.code(), Some(2));

        // A `$SHELL` that is not an absolute executable: `/bin/sh`, which
        // runs what it reads.
        for shell in ["shell", "/nowhere/shell"] {
            let _guard = spawn_guard();
            let mut child = Command::new("/bin/sh")
                .arg(&enter)
                .arg(&folder)
                .current_dir(root.path())
                .env_clear()
                .env("PATH", SYSTEM_PATH)
                .env("SHELL", shell)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(b"pwd\n").unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{shell} {out:?}");
            assert_eq!(stdout(&out), format!("{}\n", folder.display()), "{shell}");
        }

        // A ':' in the launcher folder's path would split PATH: refused,
        // naming the folder, by the window's call and by the script itself.
        let odd = Paths {
            data: root.path().join("odd:data"),
            ..paths.clone()
        };
        layout::ensure(&odd).unwrap();
        let message = format!(
            "the terminal commands are in a folder whose path holds a ':', which PATH \
             cannot carry: {}",
            odd.launchers_dir().join("bin").display()
        );
        let error = enter_script(&odd).unwrap_err().to_string();
        assert!(error.contains(&message), "{error}");
        let _guard = spawn_guard();
        let out = Command::new("/bin/sh")
            .arg(odd.launchers_dir().join("enter"))
            .arg(&folder)
            .env_clear()
            .env("PATH", SYSTEM_PATH)
            .env("SHELL", &shell)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(stderr(&out), format!("enter: {message}\n"));
        assert!(stdout(&out).is_empty(), "{out:?}");
    }
}
