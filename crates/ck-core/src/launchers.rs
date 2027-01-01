//! Terminal commands by their own names (Linux only, D47, D26). Generated `sh` scripts in
//! `<data>/launchers/bin` run the runtimes; fixed stubs in `~/.local/bin` call them. Only files
//! carrying our marker are ever rewritten or removed; profiles and PATH are never edited.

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

/// Another Node version manager found in the home folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeManager {
    Nvm,
    Fnm,
    Volta,
    Asdf,
}

/// Found by folder existence alone; nothing in them is read, run or changed.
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
    /// Something not ours is there, while its runtime is installed.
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
    /// The PATH entry joined with the tool, not resolved.
    pub path: PathBuf,
}

/// What keeps the commands out of `~/.local/bin` altogether.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// A linked `~/.local` or `~/.local/bin`; nothing is written through it.
    BinDirLinked,
}

/// The terminal commands, as the Settings page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// The stored switch.
    pub enabled: bool,
    /// Whether this process's PATH lists `<home>/.local/bin`.
    pub dir_on_path: bool,
    /// For each stub of ours, another program of that name that comes first on PATH.
    pub first_on_path: Vec<FirstOnPath>,
    /// One entry per [`TOOLS`] item, in that order.
    pub tools: Vec<Tool>,
    /// What keeps every command out of `~/.local/bin`, whatever the switch.
    pub problem: Option<Problem>,
}

/// The terminal commands' state. Odd entries read as [`ToolState::Foreign`], not errors.
pub fn status(paths: &Paths) -> Result<Status> {
    imp::status(paths)
}

/// Stores the switch, then [`reconcile`]s. Refused in a debug build's standard profile.
pub fn set_enabled(paths: &Paths, enabled: bool) -> Result<Status> {
    imp::set_enabled(paths, enabled)
}

/// [`refresh`], then brings `~/.local/bin` in line with the switch. A debug build's standard
/// profile skips `~/.local/bin`.
pub fn reconcile(paths: &Paths) -> Result<Status> {
    imp::reconcile(paths)
}

/// `<data>/launchers/bin`: what terminals and start-up commands put first on PATH.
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

/// After a Node patch update, repoints global links from `old` to `new`, or removes them.
/// Call it while `old` is still on disk.
pub(crate) fn repoint_node_links(paths: &Paths, major: &str, old: &Path, new: &Path) -> Result<()> {
    imp::repoint_node_links(paths, major, old, new)
}

/// Removes our stubs and script folders. A debug build's standard profile keeps
/// `~/.local/bin`. Returns whether anything was removed.
pub fn remove_all(paths: &Paths) -> Result<bool> {
    imp::remove_all(paths)
}

/// The PostgreSQL launcher on a chosen port, for the contract test.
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

    const MAX_STUB_BYTES: u64 = 16 * 1024;

    /// Launchers hold no secret, so everyone may execute them.
    const EXEC_MODE: u32 = 0o755;

    const DATA_MODE: u32 = 0o600;

    /// The PATH the generated scripts run their helper programs with.
    const HELPER_PATH: &str = "/usr/bin:/bin";

    /// The mode of a `~/.local` this module creates.
    const LOCAL_MODE: u32 = 0o700;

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

    /// `lts/<codename>` names and their majors, from nodejs.org's release index.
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

    /// The second line of every launcher, which marks it ours. Opaque, so a rename keeps it.
    pub(super) const MARKER: &str =
        "# launcher 5e0c7a91d2b4 (generated: rewritten or removed automatically)";

    /// Older shims' second line, frozen so they stay ours after a rename.
    pub(super) const LEGACY_MARKER: &str = "# CK Dev shim (ck shims off removes it)";

    /// Set to `<tool>:<pid>:<hops>` before handing over to another program, to stop loops: the
    /// same tool and pid, or eight hops, skips the PATH walk.
    const HANDOVER_GUARD: &str = "_l_5e0c7a91d2b4";

    /// The words Composer reads as `self-update`.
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

    /// A tool counts as installed while its generated script exists.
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

    /// Off removes our stubs first, so a later failure never leaves them live. Every step is
    /// tried; the first error is returned.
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

    /// A `:` in the launcher folder is refused here too, so the window can show why.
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

    /// A debug build in the standard profile never touches the real `~/.local/bin`.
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

    /// Writes the scripts the installed runtimes need and removes the rest. Returns the tools.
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

        // Write the option file and npm folders first. A failed npm folder does not stop the
        // scripts; its error is returned after.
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
        // Removed only after the scripts that named it.
        if mysql.is_none() {
            remove_file(&cnf)?;
        }
        write_private(&dir.join(ENTER), &enter_text(&scripts)?, EXEC_MODE)?;
        match prefix_error {
            Some(error) => Err(error),
            None => Ok(written),
        }
    }

    /// Makes one major's npm global folder and `etc/npmrc`, keeping the user's lines. A file
    /// that is not UTF-8, or a link, is left alone.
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

    /// The global npmrc: our `prefix` plus the user's other lines. No `prefix` for a path holding
    /// `$`, which npm expands; `None` when there is nothing to write.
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

    /// Whether npm's `ini` reads `line` as the key `prefix`.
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
        // corepack links are relative to the real folder, which may be reached through a link.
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

    /// `target` with its version folder renamed, or `None` if it ends outside `roots`. Resolved
    /// lexically from `base`.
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

    /// One site: canonical folder without trailing `/`, line, slug and Node major (may be empty).
    pub(super) struct SiteRow {
        pub(super) root: String,
        pub(super) line: String,
        pub(super) slug: String,
        pub(super) node: String,
    }

    /// A folder that cannot be resolved or quoted is left out.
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

    /// Runs a helper from [`HELPER_PATH`] in the C locale, so the caller's PATH or functions
    /// cannot replace it.
    const HELPER: &str = r#"_l_run() (
	PATH=$_l_helpers
	LC_ALL=C
	export LC_ALL
	exec "$@"
)
"#;

    /// Line resolution for both PHP scripts: sets `_l_line`, `_l_php`, `_l_ini` and `PHPRC`, or
    /// stops with an error. `$@` is untouched.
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

    /// `_l_refused "$@"`: whether Composer would run `self-update` (D38). A guard against the
    /// obvious spellings, not a security boundary.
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

    /// Every prefix of each word at least `min` long, case-insensitive, for a `case` arm.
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

        /// The newest major that has `tool`.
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
                // A `:` in either folder would split PATH.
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

    /// Major resolution for the Node scripts. Hands over only to a program after ours on PATH,
    /// since one before it called us. Order: version file, site, that program, newest major.
    /// Reads only a candidate's first bytes: dash reads a line byte by byte.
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
		_l_line2=$(_l_run head -c 256 "$_l_candidate" 2>/dev/null | { IFS= read -r _l_line1; IFS= read -r _l_line2; printf %s "$_l_line2"; })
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

    const NODE_EXEC: &str = r#"[ -z "$_l_main" ] || exec "$_l_root/bin/node" "$_l_main" "$@"
exec "$_l_root/bin/node" "$@"
"#;

    /// Gives `corepack enable`/`disable` the npm global `bin`, so links never land in the
    /// verified runtime folder.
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

    /// A MySQL client launcher: adds our option file only when the user targets no server or
    /// option file. Options are read as MySQL 8.4's `my_getopt` does.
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

    /// Each client's value-taking short options besides `-h`, `-P`, `-S`: (value may be the next
    /// argument, value only attached). From MySQL 8.4's `my_long_options`.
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

    /// Adds our port only when no `-h`, `-p`, `-s` or `-u` comes before the command. Every option
    /// is taken to have a value, so a value is never read as the command.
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

    /// A PostgreSQL client launcher. Adds `--host`, `--port`, `--username` only when no argument or
    /// `PG*` variable targets one; as arguments, so `psql`'s `\!` children never inherit them.
    /// Options are read as glibc's `getopt_long` does.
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

    /// The socket folder, else `127.0.0.1`. A `,` would make libpq read a host list.
    pub(super) fn postgresql_host(paths: &Paths, port: u16) -> Result<String> {
        Ok(match config::postgresql_socket_dir(paths, port)? {
            Some(run) if !plain_text(&run)?.contains(',') => plain_text(&run)?.to_owned(),
            _ => "127.0.0.1".to_owned(),
        })
    }

    /// One client's options, from PostgreSQL 18's `getopt_long` tables. `-h`, `-p`, `-U` are
    /// the same everywhere and not listed.
    pub(super) struct PostgresqlOptions {
        /// Short options whose value may be a connection string.
        pub(super) short_dbs: &'static str,
        /// The other short options that take a value.
        pub(super) short_values: &'static str,
        /// Long options as `name:kind`: `h` host, `p` port, `U` user, `d` database or connection
        /// string, `v` value, `f` no value.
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
            // `-l` is read as a connection string too.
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

    /// The scan all PostgreSQL launchers share; `_l_long` matches long names as glibc does.
    /// Help and version run with nothing added.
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

    /// The MySQL client option file: our socket, and `root` per tool. No port or host, so a host
    /// from `~/.my.cnf` keeps its own port.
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

    fn cnf_value(path: &Path) -> Result<String> {
        let text = plain_text(path)?;
        Ok(format!(
            "\"{}\"",
            text.replace('\\', "\\\\").replace('"', "\\\"")
        ))
    }

    /// The script that opens the user's shell in a folder with the launchers first on PATH. A
    /// launcher folder holding `:` cannot go on PATH.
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

    /// The stub for `tool`. Without its target, the PATH walk skips relative entries, our folder
    /// and marked files, so stubs and old shims cannot loop.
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

    /// One pass, so a value that holds another key is never expanded.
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

    /// PATH is split by hand, not through `IFS`, so the caller's variables stay untouched.
    /// Only a candidate's first bytes are read: dash reads a line byte by byte.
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
	_l_line2=$(PATH=/usr/bin:/bin head -c 256 "$_l_candidate" 2>/dev/null | { IFS= read -r _l_line1; IFS= read -r _l_line2; printf %s "$_l_line2"; })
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

    /// Writes stubs for `wanted`, removes ours for other tools, leaves foreign entries.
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
                    if fs::read(&file).ok().as_deref() != Some(text.as_bytes()) {
                        replace_ours(&file, &text, id)?;
                    }
                }
            }
        }
        Ok(())
    }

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

    /// A linked folder holds nothing of ours: we never write through one.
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

    fn linked_bin_dir(home: &Path) -> bool {
        [home.join(".local"), bin_dir(home)]
            .iter()
            .any(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()))
    }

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

    /// Skips relative and empty entries, as the stubs do.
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

    /// Rechecked just before replacing or removing. This narrows the race but cannot close it.
    pub(super) fn still_same(file: &Path, id: FileId) -> bool {
        matches!(find(file), Ok(Found::Ours(now)) if now == id)
    }

    /// Never follows a link. Ours means the shebang then [`MARKER`] or [`LEGACY_MARKER`].
    pub(super) fn find(file: &Path) -> Result<Found> {
        let opened = match ck_sys::unix::open_no_follow(file) {
            Ok(opened) => opened,
            // A link (`O_NOFOLLOW`) or an unreadable file is never ours.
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

    pub(super) fn sh_str(text: &str) -> Result<String> {
        if text.chars().any(char::is_control) {
            return Err(Error::Internal(format!(
                "{} holds a control character, so no launcher is written for it",
                text.escape_debug()
            )));
        }
        Ok(format!("'{}'", text.replace('\'', r"'\''")))
    }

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

    /// Temporary file then rename: `sh` reads a running script as it goes.
    fn write_private(file: &Path, text: &str, mode: u32) -> Result<()> {
        let same_mode = fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o7777 == mode);
        if same_mode && fs::read(file).ok().as_deref() == Some(text.as_bytes()) {
            return Ok(());
        }
        replace(file, text, mode)
    }

    fn remove_file(file: &Path) -> Result<()> {
        match fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("remove", file, e)),
        }
    }

    /// A link is removed as a link, never followed.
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

    /// A link or file in either place is refused.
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

    fn existing_bin_dir(home: &Path) -> Result<Option<PathBuf>> {
        let bin = bin_dir(home);
        for dir in [&home.join(".local"), &bin] {
            if !real_dir(dir)? {
                return Ok(None);
            }
        }
        Ok(Some(bin))
    }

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

    /// Hard-links a full temporary file into place, which never replaces anything.
    fn write_new(file: &Path, text: &str) -> Result<()> {
        let temp = write_temp(file, text, EXEC_MODE)?;
        let result = match fs::hard_link(&temp, file) {
            Ok(()) => Ok(()),
            // Something appeared since the inspection: leave it.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            // No hard links here: write in place, which also never replaces.
            Err(_) => match create_new_file(file, text, EXEC_MODE) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(Error::io("create", file, e)),
            },
        };
        let _ = fs::remove_file(&temp);
        result
    }

    /// A link at the path is replaced, never followed.
    fn replace(file: &Path, text: &str, mode: u32) -> Result<()> {
        rename_over(&write_temp(file, text, mode)?, file)
    }

    /// [`replace`], rechecking the stub is still ours right before the rename.
    pub(super) fn replace_ours(file: &Path, text: &str, id: FileId) -> Result<()> {
        let temp = write_temp(file, text, EXEC_MODE)?;
        if !still_same(file, id) {
            let _ = fs::remove_file(&temp);
            return Ok(());
        }
        rename_over(&temp, file)
    }

    fn rename_over(temp: &Path, file: &Path) -> Result<()> {
        let result = fs::rename(temp, file).map_err(|e| Error::io("replace", file, e));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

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

    /// A file this call could not finish is removed; an existing one is untouched.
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

    /// A no-op here, so callers on every OS never fail.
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
        reconcile_in, remove_all_in, replace_ours, status_with, still_same, stub, write_scripts,
    };
    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::config;
    use crate::layout;
    use crate::paths::{BuildKind, Profile};
    use crate::settings;
    use crate::site::{self, Site};
    use crate::test_support::{TempDir, spawn_guard};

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

    fn fake(tag: &str) -> String {
        format!(
            "#!/bin/sh\nprintf 'ran {tag}\\n'\nprintf 'PHPRC=%s\\n' \"${{PHPRC-unset}}\"\n\
             for arg; do printf '<%s>\\n' \"$arg\"; done\n"
        )
    }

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

    /// D11's order: `.php-version` (owned by the user or root, not a link), then the deepest
    /// site, then the newest line.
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

        let out = run(&outside, SYSTEM_PATH);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            stdout(&out),
            format!(
                "ran php php\nPHPRC={0}\n<-c>\n<{0}>\n<a b>\n<-->\n<it's>\n",
                ini85.display()
            )
        );
        let out = run(&nested, SYSTEM_PATH);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
        let out = run(&projects, SYSTEM_PATH);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            stderr(&out).contains("PHP 8.3 (from the site projects) is not installed"),
            "{out:?}"
        );

        let file = outside.join(".php-version");
        fs::write(&file, "  8.4.12  \n# a comment\n").unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
        let other = root.path().join("other-user");
        executable(&other.join("id"), "#!/bin/sh\necho 4242\n");
        let out = run(&outside, &format!("{}:{SYSTEM_PATH}", other.display()));
        assert!(
            stdout(&out).contains(&format!("PHPRC={}", ini84.display())),
            "{out:?}"
        );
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

        fs::remove_file(&ini85).unwrap();
        let out = run(&outside, SYSTEM_PATH);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stderr(&out).contains("do not exist yet"), "{out:?}");
    }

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
        assert_eq!(
            run("mysql", &["-psecret", "--", "-hx"]),
            format!("ran mysql mysql\nPHPRC=unset\n{extra}<-psecret>\n<-->\n<-hx>\n")
        );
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
        for tool in &tools {
            for flag in ["--help", "--version", "-V", "-?"] {
                assert_eq!(
                    run_env(tool, &[flag], &[]),
                    plain(tool, &[flag]),
                    "{tool} {flag}"
                );
            }
        }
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
        assert_eq!(
            run_env("createuser", &["-d", "host=db"], &[]),
            ours("createuser", &["-d", "host=db"])
        );
        assert_eq!(
            run_env("psql", &["-l", "host=db"], &[]),
            plain("psql", &["-l", "host=db"])
        );

        assert_eq!(postgresql_host(&paths, 15432).unwrap(), socket);
        for odd in ["a,b".to_owned(), "x".repeat(120)] {
            let odd = Paths {
                data: root.path().join(odd),
                ..paths.clone()
            };
            assert_eq!(postgresql_host(&odd, 15432).unwrap(), "127.0.0.1");
        }
    }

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

        fs::remove_dir_all(&php).unwrap();
        assert_eq!(states(&reconcile())[0], ("php", ToolState::NotInstalled));
        assert!(!dir.join("php").exists());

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

        // The enter script cannot replace a folder, so writing fails.
        let enter = paths.launchers_dir().join("enter");
        fs::remove_file(&enter).unwrap();
        fs::create_dir(&enter).unwrap();
        settings::update(&paths, |stored| stored.terminal_commands = false).unwrap();
        assert!(reconcile_in(BuildKind::Debug, &paths).is_err());
        assert!(!dir.join("php").exists());
        fs::remove_dir(&enter).unwrap();
        assert!(set_enabled(&paths, true).unwrap().enabled);
        assert!(dir.join("php").exists());

        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::rename(&dir, root.path().join("moved-bin")).unwrap();
        symlink(&elsewhere, &dir).unwrap();
        assert!(reconcile_in(BuildKind::Debug, &paths).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        let status = status_with(&paths, true, None).unwrap();
        assert_eq!(status.problem, Some(Problem::BinDirLinked));
        settings::update(&paths, |stored| stored.terminal_commands = false).unwrap();
        let status = reconcile_in(BuildKind::Debug, &paths).unwrap();
        assert!(!status.enabled);
        assert_eq!(status.problem, Some(Problem::BinDirLinked));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        fs::remove_file(&dir).unwrap();
        assert_eq!(status_with(&paths, false, None).unwrap().problem, None);
    }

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
        let before = fs::read(&file).unwrap();
        replace_ours(&file, "newer", id).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        fs::write(&file, format!("#!/bin/bash\n{MARKER}\n")).unwrap();
        assert!(matches!(find(&file).unwrap(), Found::Foreign));
    }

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

    fn fake_node(tag: &str) -> String {
        format!(
            "#!/bin/sh\nprintf 'ran {tag}\\n'\n\
             printf 'GLOBALCONFIG=%s\\n' \"${{NPM_CONFIG_GLOBALCONFIG-unset}}\"\n\
             printf 'PATH=%s\\n' \"${{PATH-unset}}\"\n\
             for arg; do printf '<%s>\\n' \"$arg\"; done\n"
        )
    }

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

    /// Run with no `node` on the caller's PATH, as this machine may have one in `/usr/bin`.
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

        let out = run(&outside);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(ran(&out), "ran node 26");
        assert!(stdout(&out).ends_with("<-v>\n"), "{out:?}");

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
        fs::write(&nvmrc, "16\n").unwrap();
        fs::write(outside.join(".node-version"), "22\n").unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 16");
        fs::write(nested.join(".node-version"), "22\n").unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 22");
        fs::remove_file(nested.join(".node-version")).unwrap();
        fs::remove_file(outside.join(".node-version")).unwrap();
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
        fs::remove_file(&nvmrc).unwrap();
        let target = root.path().join("nvmrc-target");
        fs::write(&target, "16\n").unwrap();
        symlink(&target, &nvmrc).unwrap();
        assert_eq!(ran(&run(&nested)), "ran node 26");
        fs::remove_file(&nvmrc).unwrap();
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
        // `npm config set -g` rewrites the file without our header.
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

        // Node 26 ships no corepack.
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
        let out = run_in(&stubs.join("npm"), &folder, &caller, &[]);
        assert!(stdout(&out).starts_with("ran node 26\n"), "{out:?}");
        // An ELF, whose first lines the walk reads.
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

        fs::remove_dir_all(paths.runtime_versions_dir(&RuntimeName::new("node").unwrap())).unwrap();
        reconcile_in(BuildKind::Debug, &paths).unwrap();
        for tool in ["node", "npm", "npx"] {
            assert!(!stubs.join(tool).exists(), "{tool}");
            assert!(!ours.join(tool).exists(), "{tool}");
        }
        assert!(
            paths
                .node_prefix_dir("26")
                .join("etc")
                .join("npmrc")
                .is_file()
        );

        assert!(node_managers(&paths).is_empty());
        fs::create_dir_all(paths.home.join(".local/share/fnm")).unwrap();
        fs::create_dir(paths.home.join(".volta")).unwrap();
        assert_eq!(
            node_managers(&paths),
            [NodeManager::Fnm, NodeManager::Volta]
        );
    }

    /// Models shims like nodenv, asdf or mise, which `exec` the next `node` on PATH.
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
        // As `#!/usr/bin/env node` does: another tool in the same process, not a loop.
        executable(&system.join("npm"), "#!/bin/sh\nexec node \"$@\"\n");
        let plain = format!("{}:{}", stubs.display(), system.display());
        let out = run_bounded(&stubs.join("npm"), &folder, &plain, &[]);
        assert_eq!(stdout(&out), "ran system node\n", "{out:?}");
        // This shim starts a child, so each hop has a new pid; the hop limit ends it.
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
