//! The one elevated call that writes the hosts block and installs the CA, so a first site costs one
//! prompt. Both inputs are validated in memory first; a refusal writes nothing. The CA is included
//! only while a site serves HTTPS.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::hosts::{self, ApplySummary, HostsPlan};
use crate::site::Site;
use crate::trust::{self, StoreStatus};

/// The CA is still generated; only its install waits.
pub fn trust_needed(sites: &[Site]) -> bool {
    sites.iter().any(|site| site.https)
}

/// The one elevated call the window's setup makes, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevate {
    Nothing,
    Hosts,
    HostsAndCa,
}

/// What the window's setup does, decided before anything changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupPlan {
    /// Imported into browser stores and checked in the system store.
    pub trust: bool,
    pub elevate: Elevate,
}

/// With HTTPS anywhere only the system store decides the prompt (an unreadable browser store must
/// not force one); with none, only a changed hosts file elevates.
pub fn plan(sites: &[Site], hosts_current: bool, system_trust_current: bool) -> SetupPlan {
    let trust = trust_needed(sites);
    let elevate = match (trust, hosts_current, system_trust_current) {
        (true, true, true) | (false, true, _) => Elevate::Nothing,
        (true, _, _) => Elevate::HostsAndCa,
        (false, false, _) => Elevate::Hosts,
    };
    SetupPlan { trust, elevate }
}

/// An unneeded CA reads `not_needed`.
pub fn trust_word(overall: StoreStatus, needed: bool) -> &'static str {
    if needed || overall == StoreStatus::Current {
        overall.as_str()
    } else {
        "not_needed"
    }
}

/// The three files the helper reads, named on its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupArgs {
    pub rendered: PathBuf,
    pub sites: PathBuf,
    pub ca: PathBuf,
}

/// The one accepted argument form, for the usage message.
pub const USAGE: &str = "the arguments must be --rendered <path> --sites <path> --ca <path>";

/// Each flag exactly once with an absolute path. These name files root reads, so anything else is
/// refused, never guessed.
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

/// Only [`prepare`] makes one, so only validated bytes are written.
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

/// Reads and validates all inputs before writing anything. `validate_ca` is passed in because the
/// profile check lives in `ck-certs`, which depends on this crate.
pub fn prepare(
    args: &SetupArgs,
    hosts_path: &Path,
    validate_ca: &dyn Fn(&[u8], &Path) -> Result<()>,
) -> Result<Prepared> {
    let rendered = hosts::read_helper_input(&args.rendered)?;
    let store = hosts::read_helper_input(&args.sites)?;
    let ca = hosts::read_helper_input(&args.ca)?;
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

/// Writes the hosts file if it changes, then installs the validated CA bytes.
pub fn commit(prepared: Prepared, hosts_path: &Path) -> Result<ApplySummary> {
    commit_with(prepared, hosts_path, &trust::install)
}

/// The store install injected, so tests never touch the real one.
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
            rewrite: crate::site::Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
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

    fn untouched(fixture: &Fixture, before: &str) {
        assert_eq!(fs::read(&fixture.hosts).unwrap(), before.as_bytes());
        no_temporary(fixture);
    }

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

    /// An unchanged hosts file proves the CA refusal stopped the whole call.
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
        let block = render_block(&[Site {
            slug: "myapp".to_owned(),
            root: PathBuf::from("/unused"),
            php_line: "8.5".to_owned(),
            rewrite: crate::site::Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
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

    fn site_with(slug: &str, https: bool) -> Site {
        Site {
            slug: slug.to_owned(),
            root: PathBuf::from("/unused"),
            php_line: "8.5".to_owned(),
            rewrite: crate::site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https,
            node: None,
            startup: None,
        }
    }

    #[test]
    fn the_ca_is_needed_only_while_a_site_serves_https() {
        assert!(!trust_needed(&[]));
        assert!(!trust_needed(&[
            site_with("a", false),
            site_with("b", false)
        ]));
        assert!(trust_needed(&[site_with("a", false), site_with("b", true)]));
    }

    #[test]
    fn with_every_site_on_http_the_setup_is_the_hosts_block_alone() {
        let http = [site_with("a", false), site_with("b", false)];
        for trusted in [false, true] {
            assert_eq!(
                plan(&http, false, trusted),
                SetupPlan {
                    trust: false,
                    elevate: Elevate::Hosts
                }
            );
            assert_eq!(
                plan(&http, true, trusted),
                SetupPlan {
                    trust: false,
                    elevate: Elevate::Nothing
                }
            );
        }
        assert_eq!(plan(&[], true, false).elevate, Elevate::Nothing);
    }

    #[test]
    fn one_https_site_puts_the_ca_in_the_one_prompt() {
        let mixed = [site_with("a", false), site_with("b", true)];
        for (hosts, trusted, elevate) in [
            (true, true, Elevate::Nothing),
            (false, true, Elevate::HostsAndCa),
            (true, false, Elevate::HostsAndCa),
            (false, false, Elevate::HostsAndCa),
        ] {
            assert_eq!(
                plan(&mixed, hosts, trusted),
                SetupPlan {
                    trust: true,
                    elevate
                },
                "hosts current {hosts}, system store current {trusted}"
            );
        }
    }

    #[test]
    fn an_untrusted_ca_no_site_needs_reads_not_needed() {
        for status in [
            StoreStatus::NeedsSync,
            StoreStatus::NotInstalled,
            StoreStatus::Unknown,
        ] {
            assert_eq!(trust_word(status, false), "not_needed");
            assert_eq!(trust_word(status, true), status.as_str());
        }
        assert_eq!(trust_word(StoreStatus::Current, false), "current");
        assert_eq!(trust_word(StoreStatus::Current, true), "current");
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
            os(&["--rendered", "/r", "--sites", "/s", "--ca", "/c", "extra"]),
            os(&["--rendered", "/r", "--sites", "/s", "--ca"]),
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

        // Root resolves nothing against its working folder.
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
}
