//! Terminal commands by their own names (Linux, D47): `php`, `composer`,
//! the MySQL clients, `valkey-cli` and `redis-cli` in every terminal.
//!
//! - **Two layers.** Generated POSIX `sh` scripts in `<data>/launchers/bin`
//!   ([`refresh`]) exec the runtime's own binary with their data embedded;
//!   they never call a program of ours. A fixed stub per tool in
//!   `<home>/.local/bin` ([`reconcile`]) runs that script when it is
//!   executable, otherwise the next real tool on PATH, otherwise exits
//!   127. So `~/.local/bin` changes only when a runtime comes or goes, and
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
//! - **Our defaults apply only when the user targets nothing.** The MySQL
//!   clients read `<data>/launchers/mysql-client.cnf` first
//!   (`--defaults-extra-file`: our socket, and `root` for each tool), so
//!   `~/.my.cnf` and the user's own options still win. Nothing is added
//!   when an argument names the option files or a login path, or a host,
//!   port, socket, protocol or DNS SRV name (read as MySQL reads options:
//!   whole long names, bundled short ones), or when `MYSQL_HOST`,
//!   `MYSQL_TCP_PORT` or `MYSQL_UNIX_PORT` is set. `valkey-cli` and
//!   `redis-cli` add `-p 16379` only when no `-h`, `-p`, `-s` or `-u` comes
//!   before the command.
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
//!   on PATH.
//! - **macOS and Windows:** not supported yet (D26); [`refresh`] does
//!   nothing there, so the callers that run on every OS never fail on it.

use std::path::PathBuf;

use serde::Serialize;

use crate::error::Result;
use crate::paths::Paths;

/// Every command a launcher is written for, with the runtime it runs, in
/// the order they are reported.
pub const TOOLS: [(&str, &str); 13] = [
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
];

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

/// "Remove CK Dev from this computer": removes our stubs from
/// `<home>/.local/bin` (not in a debug build's standard profile), and
/// always `<data>/launchers` and the older `<data>/shims`. Returns
/// whether anything was removed.
pub fn remove_all(paths: &Paths) -> Result<bool> {
    imp::remove_all(paths)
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
    const SCRIPTS_DIR: &str = "bin";
    const ENTER: &str = "enter";
    const MYSQL_CNF: &str = "mysql-client.cnf";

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

    /// The words Composer would read as `self-update`: unambiguous
    /// prefixes of three letters or more, in any case.
    const REFUSED_COMMANDS: [&str; 2] = ["self-update", "selfupdate"];

    pub(super) fn bin_dir(home: &Path) -> PathBuf {
        home.join(".local").join("bin")
    }

    fn scripts_dir(paths: &Paths) -> PathBuf {
        paths.launchers_dir().join(SCRIPTS_DIR)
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

    pub(super) fn enter_script(paths: &Paths) -> Result<PathBuf> {
        layout::ensure(paths)?;
        write_scripts(paths)?;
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

        let dir = paths.launchers_dir();
        layout::ensure_private_dir(&dir)?;
        let scripts = dir.join(SCRIPTS_DIR);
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

        // The option file first, so no script names one that is not there.
        if mysql.is_some() {
            write_private(&cnf, &mysql_cnf(paths)?, DATA_MODE)?;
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
        Ok(written)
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
    /// (`""` for `/`), its line and its slug.
    pub(super) struct SiteRow {
        pub(super) root: String,
        pub(super) line: String,
        pub(super) slug: String,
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
    /// absolute path to an executable file.
    pub(super) fn enter_text(scripts: &Path) -> Result<String> {
        Ok(format!(
            "{SHEBANG}\n{MARKER}\n\
             # Opens your shell in the folder given, with the launcher folder first on PATH.\n\
             _l_bin={}\n{ENTER_BODY}",
            sh_path(scripts)?
        ))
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
    /// either marker, so stubs and old shims on PATH cannot call each other.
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
    /// (ours are named `_l_*`).
    const STUB: &str = r#"#!/bin/sh
@MARKER@
# Runs @TOOL@ from the launcher folder; without it, the next @TOOL@ on PATH.
_l_target=@TARGET@
if [ -x "$_l_target" ]; then
	exec "$_l_target" "$@"
fi
_l_self=@SELF@
_l_rest=${PATH-}:
while [ -n "$_l_rest" ]; do
	_l_dir=${_l_rest%%:*}
	_l_rest=${_l_rest#*:}
	case $_l_dir in /*) ;; *) continue ;; esac
	[ "$_l_dir" = "$_l_self" ] && continue
	_l_candidate=$_l_dir/@TOOL@
	{ [ -f "$_l_candidate" ] && [ -x "$_l_candidate" ]; } || continue
	_l_line2=
	{ IFS= read -r _l_line1 && IFS= read -r _l_line2; } 2>/dev/null <"$_l_candidate"
	case $_l_line2 in
	@MARKER_Q@ | @LEGACY_Q@) continue ;;
	esac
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
    use std::path::PathBuf;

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
        Found, LEGACY_MARKER, MARKER, PhpTarget, Resolver, bin_dir, find, may_change,
        mysql_short_values, reconcile_in, remove_all_in, status_with, still_same, stub,
        write_scripts,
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

    /// The enter script opens `$SHELL` (else `/bin/sh`) in the folder with
    /// the launcher folder first on PATH, and refuses a relative folder.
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
    }
}
