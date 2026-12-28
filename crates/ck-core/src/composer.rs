//! `ck composer` and `ck exec php`: Composer and PHP run by the PHP line a
//! project uses (D11).
//!
//! The line is resolved in D11's order: the nearest `.php-version` walking
//! up from the current folder (on Unix only one the current user owns),
//! else the site whose site directory holds the current folder (the deepest
//! one), else the newest installed line. A line that is not installed is an
//! error naming it, never a silent fall back to another one.
//!
//! [`command`] only builds the program and its arguments; the caller runs
//! them. The command is the line's selected PHP with the line's generated
//! ini and the newest installed Composer's `composer.phar`, followed by the
//! user's arguments as given. The environment is the user's own:
//! `COMPOSER_HOME` and `~/.config/composer` are never set or taken over.
//! `self-update` is refused, because it would overwrite the verified
//! `composer.phar` in place; Composer is updated from CK Dev.
//!
//! [`php_command`] is the line's PHP with the same ini, plus `PHPRC`
//! naming that ini so the PHP processes it starts read it too.
//!
//! Linux and macOS only (PHP is not built for Windows).

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::config;
use crate::error::{Error, Result, escape_untrusted};
use crate::install;
use crate::paths::Paths;
use crate::site::{self, Site};
use crate::supervisor::registry;
use crate::version::PatchVersion;

/// The file name D11 reads first.
const VERSION_FILE: &str = ".php-version";

/// A `.php-version` holds a version on its first line; anything longer
/// than this is not one.
const VERSION_FILE_LIMIT: u64 = 256;

/// The command `ck composer` runs: `program` with `args`, in the caller's
/// folder and its own environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerCommand {
    /// The line's PHP: `<data>/runtimes/php/<patch>/bin/php`.
    pub program: PathBuf,
    /// `-c <ini> <composer.phar> <user arguments…>`.
    pub args: Vec<OsString>,
}

/// The command `ck exec php` runs: `program` with `args`, in the caller's
/// folder and environment plus `env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhpCommand {
    /// The line's PHP: `<data>/runtimes/php/<patch>/bin/php`.
    pub program: PathBuf,
    /// `-c <ini> <user arguments…>`.
    pub args: Vec<OsString>,
    /// `PHPRC=<ini>`; see [`php_command`].
    pub env: Vec<(OsString, OsString)>,
}

/// The variable PHP reads for its ini file.
const PHPRC_VAR: &str = "PHPRC";

/// Where a PHP line came from, for the messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineSource {
    /// A `.php-version` file, at this path.
    VersionFile(PathBuf),
    /// The site with this slug holds the folder.
    Site(String),
    /// The newest installed line.
    Newest,
}

impl LineSource {
    fn describe(&self) -> String {
        match self {
            Self::VersionFile(path) => escape_untrusted(&path.to_string_lossy()),
            Self::Site(slug) => format!("the site {slug}"),
            Self::Newest => "the newest installed line".to_owned(),
        }
    }
}

/// Builds the Composer command for `args`, run from `cwd` (absolute).
///
/// Refused: on Windows; `self-update` (and the names Composer would read as
/// it); a line that is not installed; no Composer installed; a line whose
/// ini was never generated (CK Dev writes it at every engine start).
pub fn command(paths: &Paths, cwd: &Path, args: &[OsString]) -> Result<ComposerCommand> {
    unix_only("`ck composer`")?;
    if let Some(name) = refused_command(args) {
        return Err(Error::Internal(format!(
            "`composer {}` is not run here: update Composer from {}",
            escape_untrusted(&name.to_string_lossy()),
            crate::branding::DISPLAY_NAME
        )));
    }
    let installed = install::installed(paths)?;
    let (line, program) = line_program(paths, cwd, &installed)?;
    let composer = registry::newest(&installed, "composer").ok_or_else(|| {
        Error::Internal(format!(
            "Composer is not installed; install it in {} first",
            crate::branding::DISPLAY_NAME
        ))
    })?;
    let phar = paths
        .runtime_dir(&composer.name, &composer.version)
        .join("bin")
        .join("composer.phar");
    if !phar.is_file() {
        return Err(Error::Internal(format!(
            "Composer {} has no {}; uninstall it and install it again",
            composer.version,
            phar.display()
        )));
    }
    let ini = line_ini(paths, &line)?;
    let mut full = vec![
        OsString::from("-c"),
        ini.into_os_string(),
        phar.into_os_string(),
    ];
    full.extend(args.iter().cloned());
    Ok(ComposerCommand {
        program,
        args: full,
    })
}

/// Builds the PHP command for `args`, run from `cwd` (absolute), on the
/// line [`resolve_line`] picks.
///
/// `PHPRC` names the ini because a script's children started through
/// `PHP_BINARY` (Composer scripts, `artisan serve`, PHPUnit isolation) get no
/// `-c`. Every child inherits it, so another PHP started by absolute path
/// (such as `/usr/bin/php8.3`) also reads CK Dev's ini; a `php` started by
/// name goes through the shim, whose `-c` wins.
///
/// Refused: on Windows; a line that is not installed (never a fall back to
/// another PHP); a line whose ini was never generated.
pub fn php_command(paths: &Paths, cwd: &Path, args: &[OsString]) -> Result<PhpCommand> {
    unix_only("`ck exec php`")?;
    let installed = install::installed(paths)?;
    let (line, program) = line_program(paths, cwd, &installed)?;
    let ini = line_ini(paths, &line)?;
    let mut full = vec![OsString::from("-c"), ini.clone().into_os_string()];
    full.extend(args.iter().cloned());
    Ok(PhpCommand {
        program,
        args: full,
        env: vec![(OsString::from(PHPRC_VAR), ini.into_os_string())],
    })
}

/// PHP is not built for Windows.
fn unix_only(what: &str) -> Result<()> {
    if cfg!(unix) {
        Ok(())
    } else {
        Err(Error::Internal(format!(
            "{what} is not supported on this OS yet"
        )))
    }
}

/// The line for `cwd` and its installed PHP program; a line that is not
/// installed is named with where it came from.
fn line_program(
    paths: &Paths,
    cwd: &Path,
    installed: &[install::InstalledRuntime],
) -> Result<(String, PathBuf)> {
    let sites = site::load(paths)?;
    let (line, source) = resolve_line(paths, cwd, &sites)?;
    let php = config::php_lines(paths, installed)?
        .into_iter()
        .find(|php| php.line == line)
        .ok_or_else(|| {
            Error::Internal(format!(
                "PHP {line} (from {}) is not installed; install it in {} first",
                source.describe(),
                crate::branding::DISPLAY_NAME
            ))
        })?;
    let program = config::php_program(&php.root);
    Ok((line, program))
}

/// The line's generated ini, which must exist.
fn line_ini(paths: &Paths, line: &str) -> Result<PathBuf> {
    let ini = config::php_ini_path(paths, line);
    if ini.is_file() {
        Ok(ini)
    } else {
        Err(Error::Internal(format!(
            "the settings for PHP {line} do not exist yet; start {} once so they are written",
            crate::branding::DISPLAY_NAME
        )))
    }
}

/// The PHP line for `cwd`, in D11's order, and where it came from. Does
/// not check that the line is installed; [`command`] does. Every ancestor
/// of `cwd` is searched, because sites may live outside the home folder; on
/// Unix a `.php-version` owned by another user (not root) is passed over,
/// so it cannot choose the PHP of a folder below it. `Err` when a `.php-version` is
/// unreadable or holds no version, or when no line can be resolved at all.
pub fn resolve_line(paths: &Paths, cwd: &Path, sites: &[Site]) -> Result<(String, LineSource)> {
    for folder in cwd.ancestors() {
        let file = folder.join(VERSION_FILE);
        if honoured(&file) {
            return Ok((read_version_file(&file)?, LineSource::VersionFile(file)));
        }
    }
    if let Some(site) = containing_site(cwd, sites) {
        return Ok((site.php_line.clone(), LineSource::Site(site.slug.clone())));
    }
    site::newest_installed_line(paths)
        .map(|line| (line, LineSource::Newest))
        .ok_or_else(|| {
            Error::Internal(format!(
                "no PHP line is installed; install one in {} first",
                crate::branding::DISPLAY_NAME
            ))
        })
}

/// Whether the `.php-version` at `file` counts.
#[cfg(unix)]
fn honoured(file: &Path) -> bool {
    owned_file(file, ck_sys::unix::effective_uid())
}

/// Whether the `.php-version` at `file` counts.
#[cfg(not(unix))]
fn honoured(file: &Path) -> bool {
    file.is_file()
}

/// Whether `file` is a regular file owned by the user `uid` or by root.
/// Root's counts because `sudo` and containers often write project files,
/// and another user cannot plant one.
#[cfg(unix)]
fn owned_file(file: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::metadata(file).is_ok_and(|meta| meta.is_file() && trusted_owner(meta.uid(), uid))
}

#[cfg(unix)]
fn trusted_owner(owner: u32, uid: u32) -> bool {
    owner == uid || owner == 0
}

/// The line a `.php-version` names: its first line, trimmed, a minor line
/// (`8.4`) or an exact version (`8.4.12`).
fn read_version_file(path: &Path) -> Result<String> {
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(VERSION_FILE_LIMIT).read_to_string(&mut text))
        .map_err(|e| Error::io("read", path, e))?;
    let first = text.lines().next().unwrap_or_default().trim();
    parse_line(first).ok_or_else(|| {
        Error::Internal(format!(
            "{} holds {}, not a PHP version such as 8.4",
            escape_untrusted(&path.to_string_lossy()),
            escape_untrusted(first)
        ))
    })
}

/// `8.4` → `8.4`; `8.4.12` (or a build such as `8.4.12-ck1`) → `8.4`.
fn parse_line(text: &str) -> Option<String> {
    if let Some(version) = PatchVersion::parse(text) {
        return Some(version.line());
    }
    let (major, minor) = text.split_once('.')?;
    let canonical = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'))
    };
    (canonical(major) && canonical(minor) && major.len() <= 3 && minor.len() <= 3)
        .then(|| format!("{major}.{minor}"))
}

/// The site whose site directory holds `cwd`, the deepest when several
/// do, comparing canonical paths so a link into a site still finds it. A
/// site whose folder cannot be resolved is skipped.
fn containing_site<'a>(cwd: &Path, sites: &'a [Site]) -> Option<&'a Site> {
    let cwd = cwd.canonicalize().ok()?;
    sites
        .iter()
        .filter_map(|site| {
            let root = site.root.canonicalize().ok()?;
            cwd.starts_with(&root)
                .then(|| (root.components().count(), site))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, site)| site)
}

/// The Composer command name `args` would run when it is `self-update`:
/// Composer's console takes the first argument that is not an option or an
/// option's value as the command (`-d`/`--working-dir` take the next
/// argument unless written with `=`, and a short set such as `-vd` ends in
/// one), and it runs any unambiguous case-insensitive prefix of a name, so
/// `sel` and `SELF-UP` are `self-update` too (`se` also matches `search`).
/// `global` (or any prefix of it, such as `g`) runs the rest as a command
/// of its own, so the rest is read again.
///
/// A guard against the obvious spellings, not a boundary: anyone can run
/// the phar with PHP directly.
fn refused_command(args: &[OsString]) -> Option<&OsStr> {
    let index = command_index(args)?;
    let command = args[index].as_os_str();
    let lower = command.to_string_lossy().to_ascii_lowercase();
    if !lower.is_empty() && "global".starts_with(&lower) {
        return refused_command(&args[index + 1..]);
    }
    let refused = lower.len() >= 3
        && ["self-update", "selfupdate"]
            .iter()
            .any(|name| name.starts_with(&lower));
    refused.then_some(command)
}

/// The index of the argument Composer's console reads as the command.
fn command_index(args: &[OsString]) -> Option<usize> {
    let mut value_next = false;
    for (index, arg) in args.iter().enumerate() {
        if value_next {
            value_next = false;
            continue;
        }
        let text = arg.to_string_lossy();
        if let Some(option) = text.strip_prefix('-') {
            let last = index + 1 == args.len();
            if text.contains('=') || last {
                continue;
            }
            // Symfony's short set takes its value from the next argument
            // only when the first value-taking letter (`d`) ends the set.
            value_next = option == "-working-dir"
                || (!option.starts_with('-')
                    && !option.is_empty()
                    && option.find('d') == Some(option.len() - 1));
            continue;
        }
        return Some(index);
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use super::*;
    use crate::catalog::schema::{RuntimeName, RuntimeVersion};
    use crate::layout;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        (root, paths)
    }

    fn plant(paths: &Paths, name: &str, version: &str) -> PathBuf {
        let dir = paths.runtime_dir(
            &RuntimeName::new(name).unwrap(),
            &RuntimeVersion::new(version).unwrap(),
        );
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn site(slug: &str, root: &Path, line: &str) -> Site {
        Site {
            slug: slug.to_owned(),
            root: root.to_path_buf(),
            php_line: line.to_owned(),
            front_controller: false,
            web_dir: String::new(),
            https: false,
        }
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// D11's order: the nearest `.php-version` (walking up), then the
    /// deepest site holding the folder, then the newest installed line; a
    /// version file that names no version is an error, not skipped.
    #[test]
    fn the_line_comes_from_the_version_file_then_the_site_then_the_newest() {
        let (root, paths) = profile("composer-line");
        plant(&paths, "php", "8.4.12-ck1");
        plant(&paths, "php", "8.5.13-ck1");
        let projects = root.path().join("projects");
        let app = projects.join("app");
        let nested = app.join("packages").join("lib");
        fs::create_dir_all(&nested).unwrap();
        let outside = root.path().join("elsewhere");
        fs::create_dir_all(&outside).unwrap();
        let sites = [site("projects", &projects, "8.2"), site("app", &app, "8.3")];
        let line = |cwd: &Path| resolve_line(&paths, cwd, &sites).unwrap();

        assert_eq!(line(&outside), ("8.5".to_owned(), LineSource::Newest));
        // The deepest site wins over the one around it.
        assert_eq!(
            line(&nested),
            ("8.3".to_owned(), LineSource::Site("app".to_owned()))
        );
        assert_eq!(line(&projects).0, "8.2");

        // A version file above the folder wins over the site; an exact
        // version names its line.
        let file = app.join(VERSION_FILE);
        fs::write(&file, "8.4.12\n").unwrap();
        assert_eq!(
            line(&nested),
            ("8.4".to_owned(), LineSource::VersionFile(file.clone()))
        );
        fs::write(&file, "  7.4  \n# comment\n").unwrap();
        assert_eq!(line(&nested).0, "7.4");
        // The nearest file wins.
        fs::write(nested.join(VERSION_FILE), "8.5").unwrap();
        assert_eq!(line(&nested).0, "8.5");

        fs::write(&file, "latest\n").unwrap();
        let error = resolve_line(&paths, &app, &sites).unwrap_err().to_string();
        assert!(error.contains("not a PHP version"), "{error}");

        // Nothing installed and nothing named: an error, not a guess.
        let (_empty_root, empty) = profile("composer-line-empty");
        let error = resolve_line(&empty, &outside, &[]).unwrap_err().to_string();
        assert!(error.contains("no PHP line is installed"), "{error}");
    }

    /// Only a regular file of the asking user is a version file.
    #[test]
    fn a_version_file_counts_for_its_owner_or_root() {
        let (root, _paths) = profile("composer-owner");
        let file = root.path().join(VERSION_FILE);
        let user = ck_sys::unix::effective_uid();
        assert!(!owned_file(&file, user));
        fs::write(&file, "8.4\n").unwrap();
        assert!(owned_file(&file, user));
        assert!(!owned_file(root.path(), user));
        assert!(trusted_owner(1000, 1000));
        assert!(trusted_owner(0, 1000));
        assert!(!trusted_owner(1001, 1000));
    }

    /// The command is the line's PHP with its ini, then the newest
    /// Composer's phar, then the user's arguments untouched; a line that is
    /// not installed is named, and a missing ini asks for a start first.
    #[test]
    fn the_command_runs_the_newest_composer_on_the_resolved_line() {
        let (root, paths) = profile("composer-command");
        let php = plant(&paths, "php", "8.4.12-ck1");
        let old = plant(&paths, "composer", "2.10.0-ck1");
        let new = plant(&paths, "composer", "2.11.4-ck1");
        for dir in [&old, &new] {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("bin").join("composer.phar"), b"phar").unwrap();
        }
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let args = os(&["install", "--no-dev"]);

        let error = command(&paths, &project, &args).unwrap_err().to_string();
        assert!(error.contains("start CK Dev once"), "{error}");

        let ini = config::php_ini_path(&paths, "8.4");
        fs::create_dir_all(ini.parent().unwrap()).unwrap();
        fs::write(&ini, "").unwrap();
        let built = command(&paths, &project, &args).unwrap();
        assert_eq!(built.program, php.join("bin").join("php"));
        assert_eq!(
            built.args,
            [
                OsString::from("-c"),
                ini.clone().into_os_string(),
                new.join("bin").join("composer.phar").into_os_string(),
                OsString::from("install"),
                OsString::from("--no-dev"),
            ]
        );

        fs::write(project.join(VERSION_FILE), "8.2\n").unwrap();
        let error = command(&paths, &project, &args).unwrap_err().to_string();
        assert!(error.contains("PHP 8.2"), "{error}");
        assert!(error.contains("is not installed"), "{error}");
    }

    /// `ck exec php` runs the resolved line's PHP with its ini, the user's
    /// arguments untouched, and `PHPRC` naming the same ini; with no line
    /// installed it is an error, never another PHP.
    #[test]
    fn the_php_command_runs_the_resolved_line_with_its_ini() {
        let (root, paths) = profile("composer-php");
        let project = root.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let args = os(&["-r", "echo 1;", "--", "a b"]);

        let error = php_command(&paths, &project, &args)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no PHP line is installed"), "{error}");

        let php = plant(&paths, "php", "8.5.13-ck1");
        let ini = config::php_ini_path(&paths, "8.5");
        fs::create_dir_all(ini.parent().unwrap()).unwrap();
        fs::write(&ini, "").unwrap();
        let built = php_command(&paths, &project, &args).unwrap();
        assert_eq!(built.program, php.join("bin").join("php"));
        let mut expected = vec![OsString::from("-c"), ini.clone().into_os_string()];
        expected.extend(args.iter().cloned());
        assert_eq!(built.args, expected);
        assert_eq!(built.env, [(OsString::from("PHPRC"), ini.into_os_string())]);
    }

    /// `self-update` is refused however Composer would read it: its alias,
    /// any unambiguous prefix in any case, and after global options,
    /// including `-d`'s separate value. Other commands, and an argument
    /// that is only an option's value, go through.
    #[test]
    fn self_update_is_refused_however_composer_would_read_it() {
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
            assert!(refused_command(&os(args)).is_some(), "{args:?}");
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
            assert!(refused_command(&os(args)).is_none(), "{args:?}");
        }

        let (_root, paths) = profile("composer-refused");
        let error = command(&paths, Path::new("/"), &os(&["self-update"]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("update Composer from CK Dev"), "{error}");
    }
}
