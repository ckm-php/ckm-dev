//! The one elevated call that writes the hosts block and installs the CA
//! together, so a first site costs the user a single prompt.
//!
//! The rule of the two helpers it joins holds unchanged: root reads each
//! input once, validates the hosts plan and the CA bytes in memory, and only
//! then writes those exact bytes. When either input is refused, nothing at
//! all is written.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::hosts::{self, ApplySummary, HostsPlan};
use crate::trust;

/// The three files the helper reads, named on its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupArgs {
    /// The rendered hosts block the unprivileged side wrote.
    pub rendered: PathBuf,
    /// The user's site store, which the block must match.
    pub sites: PathBuf,
    /// The profile's CA certificate.
    pub ca: PathBuf,
}

/// The one accepted argument form, for the usage message.
pub const USAGE: &str = "the arguments must be --rendered <path> --sites <path> --ca <path>";

/// Parses the arguments after the `setup-apply` word: each of the three
/// flags exactly once, in any order, each followed by its path. These name
/// the files root will read, so anything else — a duplicate, an unknown or
/// trailing argument, a missing flag or value, a non-Unicode or relative
/// path — is refused rather than guessed at. The caller exits 2 on any error here.
pub fn parse_args(args: &[OsString]) -> Result<SetupArgs> {
    let mut rendered = None;
    let mut sites = None;
    let mut ca = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let slot = match flag.to_str() {
            Some("--rendered") => &mut rendered,
            Some("--sites") => &mut sites,
            Some("--ca") => &mut ca,
            _ => return Err(usage(format!("{flag:?} is not an accepted argument"))),
        };
        if slot.is_some() {
            return Err(usage(format!("{flag:?} is given more than once")));
        }
        let value = rest
            .next()
            .ok_or_else(|| usage(format!("{flag:?} has no path after it")))?;
        let value = value
            .to_str()
            .ok_or_else(|| usage(format!("the path after {flag:?} is not Unicode")))?;
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            return Err(usage(format!("the path after {flag:?} is not absolute")));
        }
        *slot = Some(path);
    }
    match (rendered, sites, ca) {
        (Some(rendered), Some(sites), Some(ca)) => Ok(SetupArgs {
            rendered,
            sites,
            ca,
        }),
        _ => Err(usage("an argument is missing".to_owned())),
    }
}

fn usage(reason: String) -> Error {
    Error::Internal(format!("{reason}; {USAGE}"))
}

/// Everything [`commit`] writes, already validated. Only [`prepare`] makes
/// one, so validated bytes are the only way into a write.
#[derive(Debug)]
pub struct Prepared {
    hosts: HostsPlan,
    ca: Vec<u8>,
}

impl Prepared {
    /// Whether the hosts file will change.
    pub fn hosts_changes(&self) -> bool {
        matches!(self.hosts, HostsPlan::Write(_))
    }
}

/// Reads the rendered block, the site store, the CA and the hosts file
/// once each (the three named files through [`read_input`]), and
/// validates all of them before anything is written: the
/// hosts plan through [`hosts::plan`], the CA through `validate_ca`. The
/// validator is passed in because the CA profile check lives in `ck-certs`,
/// which depends on this crate.
pub fn prepare(
    args: &SetupArgs,
    hosts_path: &Path,
    validate_ca: &dyn Fn(&[u8], &Path) -> Result<()>,
) -> Result<Prepared> {
    let rendered = read_input(&args.rendered)?;
    let store = read_input(&args.sites)?;
    let ca = read_input(&args.ca)?;
    let current = fs::read(hosts_path).map_err(|e| Error::io("read", hosts_path, e))?;
    let hosts = hosts::plan(
        &rendered,
        &args.rendered,
        &store,
        &args.sites,
        &current,
        hosts_path,
    )?;
    validate_ca(&ca, &args.ca)?;
    Ok(Prepared { hosts, ca })
}

/// Writes the hosts file (only when it changes), then installs the same
/// CA bytes [`prepare`] validated into the system store.
pub fn commit(prepared: Prepared, hosts_path: &Path) -> Result<ApplySummary> {
    commit_with(prepared, hosts_path, &trust::install)
}

/// [`commit`] with the system-store install passed in, so tests never
/// write to the real store.
fn commit_with(
    prepared: Prepared,
    hosts_path: &Path,
    install: &dyn Fn(&[u8]) -> Result<()>,
) -> Result<ApplySummary> {
    let summary = match &prepared.hosts {
        HostsPlan::Write(merged) => {
            hosts::write_hosts_atomic(hosts_path, merged)?;
            ApplySummary::Applied
        }
        HostsPlan::AlreadyCurrent => ApplySummary::AlreadyCurrent,
    };
    install(&prepared.ca)?;
    Ok(summary)
}

/// The most root reads from one named file. The site store, the rendered
/// block and the CA are a few KiB each.
const MAX_INPUT: u64 = 1024 * 1024;

/// Reads one file the command line named, as root: an absolute path to a
/// regular file of at most [`MAX_INPUT`] bytes, opened without following a
/// symbolic link as its last component and without waiting on a FIFO or
/// device; what was opened is checked, not the path. A link in a folder
/// above the file is still followed: the files are the user's own, and
/// whatever is read must still pass the hosts plan and the CA profile
/// before anything is written.
fn read_input(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let refuse = |why: &str| Error::Internal(format!("{} is refused: {why}", path.display()));
    if !path.is_absolute() {
        return Err(refuse("it is not an absolute path"));
    }
    let file = ck_sys::unix::open_no_follow(path).map_err(|e| {
        if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            refuse("it is a symbolic link")
        } else {
            Error::io("open", path, e)
        }
    })?;
    let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
    if !meta.is_file() {
        return Err(refuse("it is not a regular file"));
    }
    if meta.len() > MAX_INPUT {
        return Err(refuse("it is larger than 1 MiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(refuse("it is larger than 1 MiB"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::hosts::{BEGIN_MARKER, END_MARKER, render_block};
    use crate::layout;
    use crate::paths::{Paths, Profile};
    use crate::site::{self, Site};
    use crate::test_support::TempDir;

    const FOREIGN: &str = "127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost\n";
    const CA: &[u8] = b"-----BEGIN CERTIFICATE-----\nnot parsed here\n-----END CERTIFICATE-----\n";

    /// A profile with one saved site, its rendered block, a CA file and a
    /// world-readable hosts file holding `hosts`, all in one temp folder.
    struct Fixture {
        dir: TempDir,
        args: SetupArgs,
        hosts: PathBuf,
        block: String,
    }

    fn fixture(hosts: &str) -> Fixture {
        let dir = TempDir::new("setup");
        let home = dir.path().join("home");
        fs::create_dir_all(home.join("projects").join("myapp")).unwrap();
        layout::ensure_private_dir(&dir.path().join("data")).unwrap();
        let paths = Paths {
            home: home.clone(),
            data: dir.path().join("data"),
            profile: Profile::Standard,
        };
        let app = Site {
            slug: "myapp".to_owned(),
            root: home.join("projects").join("myapp"),
            php_line: "8.5".to_owned(),
            front_controller: true,
            web_dir: String::new(),
            https: true,
        };
        site::save(&paths, std::slice::from_ref(&app)).unwrap();
        let block = render_block(&[app]);
        let rendered = dir.path().join("hosts-block.txt");
        fs::write(&rendered, &block).unwrap();
        let ca = dir.path().join("ca.crt");
        fs::write(&ca, CA).unwrap();
        let hosts_path = dir.path().join("hosts");
        fs::write(&hosts_path, hosts).unwrap();
        fs::set_permissions(&hosts_path, fs::Permissions::from_mode(0o644)).unwrap();
        Fixture {
            args: SetupArgs {
                rendered,
                sites: site::store_path(&paths),
                ca,
            },
            hosts: hosts_path,
            block,
            dir,
        }
    }

    fn accept(_: &[u8], _: &Path) -> Result<()> {
        Ok(())
    }

    /// The hosts file is exactly `before`, and no temporary was left.
    fn untouched(fixture: &Fixture, before: &str) {
        assert_eq!(fs::read(&fixture.hosts).unwrap(), before.as_bytes());
        no_temporary(fixture);
    }

    /// No hosts temporary is left in the fixture's folder.
    fn no_temporary(fixture: &Fixture) {
        let prefix = format!(".hosts{}", hosts::TEMP_INFIX);
        for entry in fs::read_dir(fixture.dir.path()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                !name.to_string_lossy().starts_with(&prefix),
                "{name:?} was left"
            );
        }
    }

    #[test]
    fn a_stale_rendered_block_is_refused_before_any_write() {
        let fixture = fixture(FOREIGN);
        fs::write(
            &fixture.args.rendered,
            format!("{BEGIN_MARKER}\n127.0.0.1 planted.test\n{END_MARKER}\n"),
        )
        .unwrap();
        let err = prepare(&fixture.args, &fixture.hosts, &accept).unwrap_err();
        assert!(
            matches!(&err, Error::Internal(message) if message.contains("stale")),
            "{err:?}"
        );
        untouched(&fixture, FOREIGN);
    }

    /// The hosts file would change, so an unchanged file proves the CA
    /// refusal stopped the whole call, not just the trust half.
    #[test]
    fn a_refused_ca_leaves_the_hosts_file_byte_identical() {
        let fixture = fixture(FOREIGN);
        let refuse = |_: &[u8], _: &Path| -> Result<()> {
            Err(Error::Internal("not the .test-only CA".to_owned()))
        };
        let err = prepare(&fixture.args, &fixture.hosts, &refuse).unwrap_err();
        assert!(
            matches!(&err, Error::Internal(message) if message.contains(".test-only")),
            "{err:?}"
        );
        untouched(&fixture, FOREIGN);
    }

    #[test]
    fn malformed_markers_are_refused_and_foreign_lines_stay() {
        let half = format!("{FOREIGN}{BEGIN_MARKER}\n127.0.0.1 myapp.test\n");
        let fixture = fixture(&half);
        let err = prepare(&fixture.args, &fixture.hosts, &accept).unwrap_err();
        assert!(
            matches!(&err, Error::Internal(message) if message.contains("markers")),
            "{err:?}"
        );
        untouched(&fixture, &half);
    }

    #[test]
    fn an_already_current_hosts_file_is_a_no_op_plan() {
        // The block depends on the domains alone, so any root spells it.
        let block = render_block(&[Site {
            slug: "myapp".to_owned(),
            root: PathBuf::from("/unused"),
            php_line: "8.5".to_owned(),
            front_controller: true,
            web_dir: String::new(),
            https: true,
        }]);
        let current = format!("{FOREIGN}{block}");
        let fixture = fixture(&current);
        assert_eq!(fixture.block, block);
        let prepared = prepare(&fixture.args, &fixture.hosts, &accept).unwrap();
        assert!(!prepared.hosts_changes());
        let installed = RefCell::new(None);
        let install = |bytes: &[u8]| -> Result<()> {
            *installed.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        };
        assert_eq!(
            commit_with(prepared, &fixture.hosts, &install).unwrap(),
            ApplySummary::AlreadyCurrent
        );
        untouched(&fixture, &current);
        assert_eq!(installed.borrow().as_deref(), Some(CA));
    }

    /// Root reads once: the validator sees the file's bytes, and the store
    /// install receives exactly those bytes, after the hosts write.
    #[test]
    fn commit_writes_the_hosts_file_then_installs_the_validated_bytes() {
        let fixture = fixture(FOREIGN);
        let validated = RefCell::new(None);
        let validate = |bytes: &[u8], _: &Path| -> Result<()> {
            *validated.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        };
        let prepared = prepare(&fixture.args, &fixture.hosts, &validate).unwrap();
        assert!(prepared.hosts_changes());
        assert_eq!(
            fs::read(&fixture.hosts).unwrap(),
            FOREIGN.as_bytes(),
            "prepare writes nothing"
        );

        let hosts_at_install = RefCell::new(None);
        let installed = RefCell::new(None);
        let install = |bytes: &[u8]| -> Result<()> {
            *hosts_at_install.borrow_mut() = Some(fs::read_to_string(&fixture.hosts).unwrap());
            *installed.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        };
        assert_eq!(
            commit_with(prepared, &fixture.hosts, &install).unwrap(),
            ApplySummary::Applied
        );

        let wanted = format!("{FOREIGN}{}", fixture.block);
        assert_eq!(fs::read_to_string(&fixture.hosts).unwrap(), wanted);
        assert_eq!(
            fs::metadata(&fixture.hosts).unwrap().permissions().mode() & 0o777,
            0o644
        );
        no_temporary(&fixture);
        assert_eq!(hosts_at_install.borrow().as_deref(), Some(wanted.as_str()));
        assert_eq!(validated.borrow().as_deref(), Some(CA));
        assert_eq!(installed.borrow().as_deref(), Some(CA));
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_arguments_are_exactly_the_three_flags_once_each() {
        let wanted = SetupArgs {
            rendered: PathBuf::from("/r"),
            sites: PathBuf::from("/s"),
            ca: PathBuf::from("/c"),
        };
        assert_eq!(
            parse_args(&os(&["--rendered", "/r", "--sites", "/s", "--ca", "/c"])).unwrap(),
            wanted
        );
        assert_eq!(
            parse_args(&os(&["--ca", "/c", "--rendered", "/r", "--sites", "/s"])).unwrap(),
            wanted
        );

        for refused in [
            // Duplicate.
            os(&[
                "--rendered",
                "/r",
                "--sites",
                "/s",
                "--ca",
                "/c",
                "--ca",
                "/d",
            ]),
            os(&[
                "--rendered",
                "/r",
                "--rendered",
                "/r",
                "--sites",
                "/s",
                "--ca",
                "/c",
            ]),
            // Unknown.
            os(&[
                "--rendered",
                "/r",
                "--sites",
                "/s",
                "--hosts",
                "/h",
                "--ca",
                "/c",
            ]),
            os(&["--rendered", "/r", "--sites", "/s", "--ca=/c"]),
            // Trailing.
            os(&["--rendered", "/r", "--sites", "/s", "--ca", "/c", "extra"]),
            os(&["--rendered", "/r", "--sites", "/s", "--ca"]),
            // Missing.
            os(&[]),
            os(&["--rendered", "/r", "--sites", "/s"]),
            os(&["--sites", "/s", "--ca", "/c"]),
        ] {
            assert!(
                parse_args(&refused).is_err(),
                "must be refused: {refused:?}"
            );
        }

        let mut not_unicode = os(&["--rendered", "/r", "--sites", "/s", "--ca"]);
        not_unicode.push(OsString::from_vec(b"/c\xff".to_vec()));
        assert!(parse_args(&not_unicode).is_err());

        // Root resolves nothing against its own working folder.
        for relative in [
            os(&["--rendered", "r", "--sites", "/s", "--ca", "/c"]),
            os(&["--rendered", "/r", "--sites", "./s", "--ca", "/c"]),
            os(&["--rendered", "/r", "--sites", "/s", "--ca", "c"]),
        ] {
            assert!(
                parse_args(&relative).is_err(),
                "must be refused: {relative:?}"
            );
        }
    }

    /// Root opens only an absolute path to a regular file of at most
    /// 1 MiB, never through a symlink, and never blocks on a FIFO.
    #[test]
    fn root_reads_only_small_regular_files_by_absolute_path() {
        let dir = TempDir::new("setup-read");
        let file = dir.path().join("ca.crt");
        fs::write(&file, CA).unwrap();
        assert_eq!(read_input(&file).unwrap(), CA);

        let refused = |path: &Path, why: &str| {
            let err = read_input(path).unwrap_err();
            assert!(err.to_string().contains(why), "{}: {err}", path.display());
        };
        refused(Path::new("ca.crt"), "absolute");

        let link = dir.path().join("link.crt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        refused(&link, "symbolic link");

        let fifo = dir.path().join("fifo.crt");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        refused(&fifo, "regular file");
        refused(dir.path(), "regular file");

        let big = dir.path().join("big.crt");
        fs::write(&big, vec![b'a'; MAX_INPUT as usize + 1]).unwrap();
        refused(&big, "larger than");
        fs::write(&big, vec![b'a'; MAX_INPUT as usize]).unwrap();
        assert_eq!(read_input(&big).unwrap().len(), MAX_INPUT as usize);
    }
}
