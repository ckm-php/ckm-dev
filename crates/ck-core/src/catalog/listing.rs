//! The Runtimes panel's data (round 24): what the signed catalog offers this
//! computer, newest first, with the installed and selected marks, and which
//! selected runtimes have a newer version to update to.
//!
//! This module reads; it never writes. [`cached_listing`] uses the verified
//! cache only — no network — so the panel paints immediately and still works
//! offline, and [`available`] refreshes through the existing verified path
//! first. Both build the same shape, so the UI never has two ways to read a
//! row.
//!
//! An expired cached catalog still lists its entries with their age: the
//! versions are worth showing, and [`Listing::expired`] (like the artifact
//! check) is what stops an install from it.
//!
//! The listing also carries the app's own update offer ([`Listing::app`]),
//! by [`app_update::offer`]'s rule for this build and computer, so the
//! window reads it from the same verified catalog as the runtimes.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::time::SystemTime;

use super::{Catalog, cached, check_expiry, refresh};
use crate::app_update::{self, AppUpdate};
use crate::catalog::schema::{Platform, RuntimeName, RuntimeVersion};
use crate::catalog::trust::Trust;
use crate::download::transport::Transport;
use crate::error::Result;
use crate::install::InstalledRuntime;
use crate::paths::Paths;
use crate::runtime;
use crate::version::PatchVersion;

/// One catalog version the picker shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRuntime {
    pub name: RuntimeName,
    pub version: RuntimeVersion,
    /// The version without our build part, the one the window shows:
    /// "8.5.13" for `8.5.13-ck2` or `8.5.13-20261227-01`. The whole version
    /// when it has no such shape.
    pub upstream: String,
    /// The build's label ([`crate::version::Build::label`]): "2" for
    /// `-ck2`, "2026-12-27" or "2026-12-27 #2" for a dated build; `None`
    /// without one.
    pub build: Option<String>,
    /// The SPDX expression shown beside the row.
    pub license: String,
    /// The release notes the catalog carries for this version.
    pub notes: Option<String>,
    /// This exact version is on disk.
    pub installed: bool,
    /// This is the version the runtime runs: the selected patch of its PHP
    /// line, the selected version of a single slot (Nginx, MySQL, Valkey,
    /// Mailpit, phpMyAdmin), or a tool's newest installed version (the
    /// patch of each installed Node major).
    pub selected: bool,
}

/// A selected installed runtime with a newer catalog version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub name: RuntimeName,
    /// The selected installed version.
    pub installed: RuntimeVersion,
    /// The newest catalog version newer than `installed`.
    pub newest: RuntimeVersion,
    /// `newest` is already on disk, so the action only selects it.
    pub newest_installed: bool,
    /// Whether `newest` is a new upstream version or only a new build of
    /// the installed one.
    pub kind: UpdateKind,
    /// Every catalog version the update moves past, newest first: from
    /// `newest` down to the one just above `installed`, so the notes of a
    /// skipped version are shown too.
    pub changes: Vec<Change>,
}

/// What an update changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateKind {
    /// A newer upstream version ("8.5.12" to "8.5.13").
    Upstream,
    /// The same upstream version, rebuilt (`-ck1` to `-ck2`, or `-ck3` to
    /// a dated build).
    Rebuild,
}

impl UpdateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Rebuild => "rebuild",
        }
    }
}

/// One catalog version an update moves past.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub version: RuntimeVersion,
    /// As [`AvailableRuntime::upstream`].
    pub upstream: String,
    /// As [`AvailableRuntime::build`].
    pub build: Option<String>,
    /// The same upstream version as the step below it: the next older
    /// change, or the installed version for the oldest change.
    pub rebuild: bool,
    pub notes: Option<String>,
}

/// The whole Runtimes panel in one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The catalog's sequence.
    pub sequence: u64,
    /// Unix seconds; nothing installs at or after this.
    pub expires: u64,
    /// `now` is at or past `expires`: the rows are shown, installs refused.
    pub expired: bool,
    /// Seconds since the cached catalog was written, when it is known.
    pub age_seconds: Option<u64>,
    /// Newest first per runtime name; runtimes in name order.
    pub runtimes: Vec<AvailableRuntime>,
    /// One per selected installed runtime with a newer version.
    pub updates: Vec<Update>,
    /// A newer release of this app with a package for this computer;
    /// never offered from an expired catalog.
    pub app: Option<AppUpdate>,
}

/// The listing from the cached catalog only: no network. `Ok(None)` when
/// none is cached. An expired cache is still listed (see the module notes).
pub fn cached_listing(paths: &Paths, trust: &Trust, now: SystemTime) -> Result<Option<Listing>> {
    let Some(catalog) = cached(paths, trust)? else {
        return Ok(None);
    };
    build(paths, &catalog, now).map(Some)
}

/// Refreshes the signed catalog through `transport` (the existing verified
/// path) and builds its listing.
pub fn available(
    paths: &Paths,
    trust: &Trust,
    transport: &dyn Transport,
    url: &str,
    now: SystemTime,
) -> Result<Listing> {
    let catalog = refresh(paths, trust, transport, url, now)?;
    build(paths, &catalog, now)
}

/// One row's source data, after the platform filter and the dedupe.
struct Entry {
    name: RuntimeName,
    version: RuntimeVersion,
    license: String,
    notes: Option<String>,
}

fn build(paths: &Paths, catalog: &Catalog, now: SystemTime) -> Result<Listing> {
    let entries = entries(catalog);
    let installed = runtime::installed_with_selection(paths)?;
    let on_disk: HashSet<(&str, &str)> = installed
        .iter()
        .map(|(runtime, _)| (runtime.name.as_str(), runtime.version.as_str()))
        .collect();
    let selected: HashSet<(&str, &str)> = installed
        .iter()
        .filter(|(_, selected)| *selected)
        .map(|(runtime, _)| (runtime.name.as_str(), runtime.version.as_str()))
        .collect();
    let runtimes = entries
        .iter()
        .map(|entry| {
            let key = (entry.name.as_str(), entry.version.as_str());
            let (upstream, build) = split(&entry.name, &entry.version);
            AvailableRuntime {
                name: entry.name.clone(),
                version: entry.version.clone(),
                upstream,
                build,
                license: entry.license.clone(),
                notes: entry.notes.clone(),
                installed: on_disk.contains(&key),
                selected: selected.contains(&key),
            }
        })
        .collect();
    let expired = check_expiry(catalog.expires(), now).is_err();
    Ok(Listing {
        sequence: catalog.sequence(),
        expires: catalog.expires(),
        expired,
        age_seconds: cache_age(paths, now),
        runtimes,
        updates: updates_of(&installed, &entries),
        app: app_update::offer(
            catalog.app(),
            env!("CARGO_PKG_VERSION"),
            Platform::current(),
            expired,
        ),
    })
}

/// The catalog's versions for this computer, one row per name and version,
/// newest first per name, then in name order.
fn entries(catalog: &Catalog) -> Vec<Entry> {
    let Some(platform) = Platform::current() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for runtime in catalog.runtimes() {
        if !runtime
            .artifacts
            .iter()
            .any(|artifact| artifact.os == platform.os && artifact.arch == platform.arch)
        {
            continue;
        }
        // One version may be split over several entries (one per platform),
        // and the platform filter can keep more than one of them here.
        if !seen.insert((runtime.name.as_str(), runtime.version.as_str())) {
            continue;
        }
        entries.push(Entry {
            name: runtime.name.clone(),
            version: runtime.version.clone(),
            license: runtime.license.clone(),
            notes: runtime.notes.clone(),
        });
    }
    entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| newest_first(&a.name, &a.version, &b.version))
    });
    entries
}

/// The newest version of `name` the catalog offers this computer, the row
/// the Runtimes listing shows first: what `ck install nginx` (or `mysql`,
/// `valkey`, `mailpit`) installs when no version is named.
pub(crate) fn newest(catalog: &Catalog, name: &RuntimeName) -> Option<RuntimeVersion> {
    entries(catalog)
        .into_iter()
        .find(|entry| entry.name == *name)
        .map(|entry| entry.version)
}

/// The newest version of `name` in `line` ([`crate::version::line_of`]:
/// Node's major) the catalog offers this computer: what a Node major's
/// update installs.
pub(crate) fn newest_in_line(
    catalog: &Catalog,
    name: &RuntimeName,
    line: &str,
) -> Option<RuntimeVersion> {
    entries(catalog)
        .into_iter()
        .filter(|entry| entry.name == *name)
        .find(|entry| {
            PatchVersion::parse_runtime(name.as_str(), entry.version.as_str())
                .is_some_and(|parsed| crate::version::line_of(name.as_str(), &parsed) == line)
        })
        .map(|entry| entry.version)
}

/// A version's upstream part and build label; the whole version and no
/// build when it is not in the shape our builds use for `name`.
fn split(name: &RuntimeName, version: &RuntimeVersion) -> (String, Option<String>) {
    match PatchVersion::parse_runtime(name.as_str(), version.as_str()) {
        Some(parsed) => (parsed.upstream(), parsed.build().label()),
        None => (version.as_str().to_owned(), None),
    }
}

/// Newest first among the versions of `name`: dotted versions and their
/// build part compare as [`PatchVersion`] orders them; anything else sorts
/// after them, by text.
fn newest_first(name: &RuntimeName, a: &RuntimeVersion, b: &RuntimeVersion) -> Ordering {
    match (
        PatchVersion::parse_runtime(name.as_str(), a.as_str()),
        PatchVersion::parse_runtime(name.as_str(), b.as_str()),
    ) {
        (Some(parsed_a), Some(parsed_b)) => parsed_b
            .cmp(&parsed_a)
            .then_with(|| b.as_str().cmp(a.as_str())),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.as_str().cmp(a.as_str()),
    }
}

/// Updates mirror `ck update`'s own rules ([`runtime::update_allowed`]): a
/// newer exact patch of the same PHP line, a newer MySQL or Valkey of the
/// same line (8.4 stays 8.4, 9.2 stays 9.2), a newer Node or PostgreSQL of
/// the same major, or any newer Nginx, Mailpit, phpMyAdmin or Composer.
/// Only the selected installed version of a runtime (a tool's newest, each
/// Node major's patch) is the thing that would change, so only it is
/// offered, and an unparseable version never is (update refuses those).
/// Every version the same rules allow is one of the update's changes.
fn updates_of(installed: &[(InstalledRuntime, bool)], entries: &[Entry]) -> Vec<Update> {
    let on_disk: HashSet<(&str, &str)> = installed
        .iter()
        .map(|(runtime, _)| (runtime.name.as_str(), runtime.version.as_str()))
        .collect();
    let mut updates = Vec::new();
    for (runtime, selected) in installed {
        let slotted = runtime.name.as_str() == "php"
            || runtime::SINGLE_SLOTS.contains(&runtime.name.as_str())
            || runtime::TOOLS.contains(&runtime.name.as_str());
        if !*selected || !slotted {
            continue;
        }
        let Some(current) =
            PatchVersion::parse_runtime(runtime.name.as_str(), runtime.version.as_str())
        else {
            continue;
        };
        // `entries` is newest first per name, so the first change is the
        // newest.
        let allowed: Vec<(PatchVersion, &Entry)> = entries
            .iter()
            .filter(|entry| entry.name == runtime.name)
            .filter_map(|entry| {
                let candidate =
                    PatchVersion::parse_runtime(entry.name.as_str(), entry.version.as_str())?;
                runtime::update_allowed(runtime.name.as_str(), &current, &candidate)
                    .then_some((candidate, entry))
            })
            .collect();
        let Some((newest_parsed, newest_entry)) = allowed.first() else {
            continue;
        };
        let kind = if newest_parsed.same_upstream(&current) {
            UpdateKind::Rebuild
        } else {
            UpdateKind::Upstream
        };
        let changes = allowed
            .iter()
            .enumerate()
            .map(|(index, (candidate, entry))| {
                let below = allowed.get(index + 1).map_or(&current, |(older, _)| older);
                Change {
                    version: entry.version.clone(),
                    upstream: candidate.upstream(),
                    build: candidate.build().label(),
                    rebuild: candidate.same_upstream(below),
                    notes: entry.notes.clone(),
                }
            })
            .collect();
        let newest = newest_entry.version.clone();
        updates.push(Update {
            newest_installed: on_disk.contains(&(runtime.name.as_str(), newest.as_str())),
            name: runtime.name.clone(),
            installed: runtime.version.clone(),
            newest,
            kind,
            changes,
        });
    }
    updates
}

/// How long ago the cached catalog was written, from its file's mtime.
fn cache_age(paths: &Paths, now: SystemTime) -> Option<u64> {
    let path = paths.catalog_file();
    let modified = fs::metadata(path).and_then(|meta| meta.modified()).ok()?;
    Some(now.duration_since(modified).map_or(0, |age| age.as_secs()))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::{Value, json};

    use super::*;
    use crate::catalog::accept;
    use crate::catalog::schema::{Arch, Os};
    use crate::catalog::trust::SIGNING_CONTEXT;
    use crate::catalog::trust::test_signing::{self, TestKey};
    use crate::layout;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    const NOW: u64 = 1_800_000_000;
    const EXPIRES: u64 = NOW + 90 * 24 * 60 * 60;
    const URL: &str = "https://github.com/example/runtimes/releases/download/v1/x.tar.gz";

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[cfg(unix)]
    fn name(text: &str) -> RuntimeName {
        RuntimeName::new(text).unwrap()
    }

    #[cfg(unix)]
    fn version(text: &str) -> RuntimeVersion {
        RuntimeVersion::new(text).unwrap()
    }

    #[cfg(unix)]
    fn change(
        text: &str,
        upstream: &str,
        build: &str,
        rebuild: bool,
        notes: Option<&str>,
    ) -> Change {
        Change {
            version: version(text),
            upstream: upstream.to_owned(),
            build: Some(build.to_owned()),
            rebuild,
            notes: notes.map(str::to_owned),
        }
    }

    #[cfg(unix)]
    fn with_notes(mut runtime: Value, notes: &str) -> Value {
        runtime["notes"] = json!(notes);
        runtime
    }

    /// An isolated profile whose cache holds one signed catalog.
    struct Fixture {
        _root: TempDir,
        paths: Paths,
        trust: Trust,
    }

    impl Fixture {
        fn new(runtimes: Value) -> Self {
            Self::signed(test_signing::payload(1, EXPIRES, runtimes))
        }

        /// The cache holds `payload`, signed.
        fn signed(payload: Vec<u8>) -> Self {
            let root = TempDir::new("listing");
            let paths = Paths {
                home: root.path().to_path_buf(),
                data: root.path().join("data"),
                profile: Profile::Isolated,
            };
            layout::ensure(&paths).unwrap();
            let key = TestKey::generate();
            let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
            let envelope = key.sign(SIGNING_CONTEXT, &payload).to_bytes();
            accept(&paths, &trust, &envelope, at(NOW)).unwrap();
            Self {
                _root: root,
                paths,
                trust,
            }
        }

        fn listing(&self, now: u64) -> Listing {
            cached_listing(&self.paths, &self.trust, at(now))
                .unwrap()
                .unwrap()
        }

        #[cfg(unix)]
        /// The folder `install::installed` sees, without the archive.
        fn install_folder(&self, runtime: &str, text: &str) {
            fs::create_dir_all(self.paths.runtime_dir(&name(runtime), &version(text))).unwrap();
        }
    }

    fn runtime_for(platform: Platform, path: &str, text: &str, bytes: &[u8]) -> Value {
        test_signing::runtime(
            path,
            text,
            json!([test_signing::artifact(
                platform.os.as_str(),
                platform.arch.as_str(),
                URL,
                "tar.gz",
                bytes,
            )]),
        )
    }

    /// The other v1 platform, so a row can be proved filtered out.
    fn elsewhere(platform: Platform) -> Platform {
        if platform.os == Os::Linux {
            Platform {
                os: Os::Macos,
                arch: Arch::Aarch64,
            }
        } else {
            Platform {
                os: Os::Linux,
                arch: Arch::X86_64,
            }
        }
    }

    #[test]
    fn the_listing_keeps_this_computers_artifacts_newest_first() {
        let here = Platform::current().expect("a v1 computer");
        let there = elsewhere(here);
        let fixture = Fixture::new(json!([
            // A version split over two entries is one row here.
            runtime_for(here, "php", "8.5.12-ck1", b"old"),
            runtime_for(here, "php", "8.5.13-ck1", b"new"),
            runtime_for(there, "php", "8.5.13-ck1", b"new"),
            runtime_for(here, "nginx", "1.30.8-ck1", b"old"),
            runtime_for(here, "nginx", "1.30.8-ck2", b"new"),
            // Only another platform has it.
            runtime_for(there, "node", "22.0.0", b"node"),
        ]));

        let listing = fixture.listing(NOW);
        let rows: Vec<(&str, &str)> = listing
            .runtimes
            .iter()
            .map(|row| (row.name.as_str(), row.version.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("nginx", "1.30.8-ck2"),
                ("nginx", "1.30.8-ck1"),
                ("php", "8.5.13-ck1"),
                ("php", "8.5.12-ck1"),
            ]
        );
        assert_eq!(listing.expires, EXPIRES);
        assert!(!listing.expired);
        assert_eq!(listing.sequence, 1);
        assert!(
            listing
                .runtimes
                .iter()
                .all(|row| !row.installed && !row.selected)
        );
        assert!(listing.updates.is_empty());
    }

    // Selections and update notices are Linux/macOS only (D26).
    #[cfg(unix)]
    #[test]
    fn the_marks_and_the_update_follow_the_selection() {
        let here = Platform::current().expect("a v1 computer");
        let fixture = Fixture::new(json!([
            runtime_for(here, "php", "8.5.12-ck1", b"old"),
            // Skipped by the update, so its notes come with it.
            with_notes(
                runtime_for(here, "php", "8.5.12-ck2", b"rebuilt"),
                "Rebuilt against zlib 1.3.2.",
            ),
            with_notes(
                runtime_for(here, "php", "8.5.13-ck1", b"new"),
                "PHP 8.5.13.",
            ),
            runtime_for(here, "nginx", "1.30.8-ck1", b"old"),
            with_notes(
                runtime_for(here, "nginx", "1.30.8-ck2", b"new"),
                "Adds HTTPS.",
            ),
        ]));
        fixture.install_folder("php", "8.5.12-ck1");
        fixture.install_folder("nginx", "1.30.8-ck1");
        // A rollback pins the older PHP patch; Nginx has no pin, so the
        // newest installed version runs.
        fs::write(
            crate::config::php_selection_path(&fixture.paths, "8.5"),
            b"8.5.12-ck1\n",
        )
        .unwrap();

        let listing = fixture.listing(NOW);
        let row = |runtime: &str, text: &str| {
            listing
                .runtimes
                .iter()
                .find(|row| row.name.as_str() == runtime && row.version.as_str() == text)
                .unwrap_or_else(|| panic!("{runtime} {text} is missing"))
        };
        assert!(row("php", "8.5.12-ck1").installed);
        assert!(row("php", "8.5.12-ck1").selected);
        assert!(!row("php", "8.5.13-ck1").installed);
        assert!(!row("php", "8.5.13-ck1").selected);
        assert!(row("nginx", "1.30.8-ck1").installed);
        assert!(row("nginx", "1.30.8-ck1").selected);
        assert!(!row("nginx", "1.30.8-ck2").installed);
        // The window shows the upstream version and the build apart.
        let newest_php = row("php", "8.5.13-ck1");
        assert_eq!(newest_php.upstream, "8.5.13");
        assert_eq!(newest_php.build.as_deref(), Some("1"));
        assert_eq!(newest_php.notes.as_deref(), Some("PHP 8.5.13."));
        assert_eq!(row("php", "8.5.12-ck1").notes, None);

        assert_eq!(
            listing.updates,
            [
                Update {
                    name: name("nginx"),
                    installed: version("1.30.8-ck1"),
                    newest: version("1.30.8-ck2"),
                    newest_installed: false,
                    kind: UpdateKind::Rebuild,
                    changes: vec![change(
                        "1.30.8-ck2",
                        "1.30.8",
                        "2",
                        true,
                        Some("Adds HTTPS.")
                    )],
                },
                Update {
                    name: name("php"),
                    installed: version("8.5.12-ck1"),
                    newest: version("8.5.13-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    changes: vec![
                        change("8.5.13-ck1", "8.5.13", "1", false, Some("PHP 8.5.13.")),
                        change(
                            "8.5.12-ck2",
                            "8.5.12",
                            "2",
                            true,
                            Some("Rebuilt against zlib 1.3.2.")
                        ),
                    ],
                },
            ]
        );

        // Installing and selecting the newer patch ends the PHP notice; the
        // already-installed newest is reported as a selection-only update.
        fixture.install_folder("php", "8.5.13-ck1");
        fs::write(
            crate::config::php_selection_path(&fixture.paths, "8.5"),
            b"8.5.13-ck1\n",
        )
        .unwrap();
        let listing = fixture.listing(NOW);
        assert!(
            listing
                .updates
                .iter()
                .all(|update| update.name.as_str() != "php")
        );

        // A newer PHP version of another line is not an update to this one.
        let fixture = Fixture::new(json!([
            runtime_for(here, "php", "8.4.13-ck1", b"84"),
            runtime_for(here, "php", "8.5.13-ck1", b"85"),
        ]));
        fixture.install_folder("php", "8.4.13-ck1");
        assert!(fixture.listing(NOW).updates.is_empty());
    }

    // Selections and update notices are Linux/macOS only (D26).
    #[cfg(unix)]
    #[test]
    fn a_mysql_or_valkey_update_stays_within_its_line_and_the_others_take_any_newer() {
        let here = Platform::current().expect("a v1 computer");
        let fixture = Fixture::new(json!([
            runtime_for(here, "mysql", "8.4.13-ck1", b"old"),
            runtime_for(here, "mysql", "8.4.14-ck1", b"patch"),
            runtime_for(here, "mysql", "9.1.0-ck1", b"next line"),
            runtime_for(here, "valkey", "9.2.2-ck1", b"old"),
            runtime_for(here, "valkey", "9.2.3-ck1", b"patch"),
            runtime_for(here, "valkey", "9.3.0-ck1", b"next line"),
            runtime_for(here, "mailpit", "1.35.1-ck1", b"old"),
            runtime_for(here, "mailpit", "1.36.0-ck1", b"next line"),
            runtime_for(here, "phpmyadmin", "5.2.3-ck1", b"old"),
            runtime_for(here, "phpmyadmin", "6.0.0-ck1", b"next line"),
            runtime_for(here, "composer", "2.11.0-ck1", b"installed"),
            runtime_for(here, "composer", "2.11.4-ck1", b"newest"),
        ]));
        fixture.install_folder("mysql", "8.4.13-ck1");
        fixture.install_folder("valkey", "9.2.2-ck1");
        fixture.install_folder("mailpit", "1.35.1-ck1");
        fixture.install_folder("phpmyadmin", "5.2.3-ck1");
        // A tool runs its newest installed version, so the update is
        // offered from 2.11.0, not from the older 2.10.0.
        fixture.install_folder("composer", "2.10.0-ck1");
        fixture.install_folder("composer", "2.11.0-ck1");
        let listing = fixture.listing(NOW);
        let selected: Vec<&str> = listing
            .runtimes
            .iter()
            .filter(|row| row.name.as_str() == "composer" && row.selected)
            .map(|row| row.version.as_str())
            .collect();
        assert_eq!(selected, ["2.11.0-ck1"]);
        // In the installed order, which sorts by name.
        assert_eq!(
            listing.updates,
            [
                Update {
                    name: name("composer"),
                    installed: version("2.11.0-ck1"),
                    newest: version("2.11.4-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    changes: vec![change("2.11.4-ck1", "2.11.4", "1", false, None)],
                },
                Update {
                    name: name("mailpit"),
                    installed: version("1.35.1-ck1"),
                    newest: version("1.36.0-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    changes: vec![change("1.36.0-ck1", "1.36.0", "1", false, None)],
                },
                Update {
                    name: name("mysql"),
                    installed: version("8.4.13-ck1"),
                    newest: version("8.4.14-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    // The next line is never a change of this one.
                    changes: vec![change("8.4.14-ck1", "8.4.14", "1", false, None)],
                },
                Update {
                    name: name("phpmyadmin"),
                    installed: version("5.2.3-ck1"),
                    newest: version("6.0.0-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    changes: vec![change("6.0.0-ck1", "6.0.0", "1", false, None)],
                },
                Update {
                    name: name("valkey"),
                    installed: version("9.2.2-ck1"),
                    newest: version("9.2.3-ck1"),
                    newest_installed: false,
                    kind: UpdateKind::Upstream,
                    changes: vec![change("9.2.3-ck1", "9.2.3", "1", false, None)],
                },
            ]
        );
        // The newest in the catalog is still what a version-less install
        // picks: a first MySQL is not an update.
        let catalog = cached(&fixture.paths, &fixture.trust).unwrap().unwrap();
        assert_eq!(newest(&catalog, &name("mysql")), Some(version("9.1.0-ck1")));
    }

    /// Every installed Node major runs its own patch, so each is selected
    /// and offered its own update, within its major only; a major's update
    /// installs that major's newest catalog patch.
    #[cfg(unix)]
    #[test]
    fn each_node_major_is_selected_and_updates_within_itself() {
        let here = Platform::current().expect("a v1 computer");
        let fixture = Fixture::new(json!([
            runtime_for(here, "node", "16.20.2-20261230-01", b"16"),
            runtime_for(here, "node", "22.23.0-20261201-01", b"22 old"),
            runtime_for(here, "node", "22.24.0-20261230-01", b"22 new"),
            runtime_for(here, "node", "26.15.1-20261230-01", b"26"),
        ]));
        fixture.install_folder("node", "16.20.2-20261230-01");
        fixture.install_folder("node", "22.23.0-20261201-01");
        let listing = fixture.listing(NOW);
        let selected: Vec<&str> = listing
            .runtimes
            .iter()
            .filter(|row| row.selected)
            .map(|row| row.version.as_str())
            .collect();
        assert_eq!(selected, ["22.23.0-20261201-01", "16.20.2-20261230-01"]);
        assert_eq!(
            listing.updates,
            [Update {
                name: name("node"),
                installed: version("22.23.0-20261201-01"),
                newest: version("22.24.0-20261230-01"),
                newest_installed: false,
                kind: UpdateKind::Upstream,
                changes: vec![change(
                    "22.24.0-20261230-01",
                    "22.24.0",
                    "2026-12-30",
                    false,
                    None
                )],
            }]
        );
        let catalog = cached(&fixture.paths, &fixture.trust).unwrap().unwrap();
        assert_eq!(
            newest_in_line(&catalog, &name("node"), "22"),
            Some(version("22.24.0-20261230-01"))
        );
        assert_eq!(newest_in_line(&catalog, &name("node"), "18"), None);
    }

    #[test]
    fn an_expired_cache_still_lists_its_rows_with_their_age() {
        let here = Platform::current().expect("a v1 computer");
        let fixture = Fixture::new(json!([runtime_for(here, "php", "8.5.13-ck1", b"php"),]));
        assert!(fixture.listing(NOW).age_seconds.is_some());

        let listing = fixture.listing(EXPIRES);
        assert!(listing.expired);
        assert_eq!(listing.runtimes.len(), 1);
        assert_eq!(listing.runtimes[0].version.as_str(), "8.5.13-ck1");
        assert!(listing.age_seconds.is_some());
    }

    #[test]
    fn the_app_is_offered_only_when_newer_for_this_computer_and_unexpired() {
        let here = Platform::current().expect("a v1 computer");
        // The only package kind built so far is the Linux x86_64 deb.
        let has_package = here.os == Os::Linux && here.arch == Arch::X86_64;
        // Far above and below any real version, so bumping this build's
        // version never changes the outcome.
        let with_app = |version: &str| {
            let mut payload: Value =
                serde_json::from_slice(&test_signing::payload(1, EXPIRES, json!([]))).unwrap();
            payload["app"] = json!({
                "version": version,
                "notes": "Updates from inside the app.",
                "artifacts": [{
                    "os": "linux",
                    "arch": "x86_64",
                    "url": URL,
                    "sha256": test_signing::sha256_hex(b"deb"),
                    "size": 3,
                    "kind": "deb",
                }],
            });
            Fixture::signed(serde_json::to_vec(&payload).unwrap())
        };

        let newer = with_app("999.0.0");
        let offered = newer.listing(NOW).app;
        if has_package {
            let offered = offered.expect("a newer deb is offered");
            assert_eq!(offered.version, "999.0.0");
            assert_eq!(offered.size, 3);
            assert_eq!(offered.notes, "Updates from inside the app.");
        } else {
            assert_eq!(offered, None);
        }
        // An expired cache still lists, but offers no app.
        assert_eq!(newer.listing(EXPIRES).app, None);

        assert_eq!(with_app("0.0.0").listing(NOW).app, None);
        // No entry at all.
        let fixture = Fixture::new(json!([runtime_for(here, "php", "8.5.13-ck1", b"php")]));
        assert_eq!(fixture.listing(NOW).app, None);
    }

    // A catalog with a dated build is accepted (an app at 0.3.x accepts it
    // too and skips the row), it keeps the app's own update offer, and the
    // dated build is a rebuild of the same upstream `-ck<N>`, never the
    // other way.
    #[cfg(unix)]
    #[test]
    fn a_dated_build_is_a_rebuild_of_ck_builds_and_never_the_reverse() {
        let here = Platform::current().expect("a v1 computer");
        let mut payload: Value = serde_json::from_slice(&test_signing::payload(
            1,
            EXPIRES,
            json!([
                runtime_for(here, "php", "8.5.13-ck2", b"ck2"),
                runtime_for(here, "php", "8.5.13-ck3", b"ck3"),
                runtime_for(here, "php", "8.5.13-20261227-01", b"dated"),
                runtime_for(here, "php", "8.5.13-20261227-02", b"dated 2"),
            ]),
        ))
        .unwrap();
        payload["app"] = json!({
            "version": "999.0.0",
            "notes": "Dated builds.",
            "artifacts": [{
                "os": "linux",
                "arch": "x86_64",
                "url": URL,
                "sha256": test_signing::sha256_hex(b"deb"),
                "size": 3,
                "kind": "deb",
            }],
        });
        let fixture = Fixture::signed(serde_json::to_vec(&payload).unwrap());
        fixture.install_folder("php", "8.5.13-ck3");

        let listing = fixture.listing(NOW);
        let rows: Vec<(&str, Option<&str>)> = listing
            .runtimes
            .iter()
            .map(|row| (row.version.as_str(), row.build.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("8.5.13-20261227-02", Some("2026-12-27 #2")),
                ("8.5.13-20261227-01", Some("2026-12-27")),
                ("8.5.13-ck3", Some("3")),
                ("8.5.13-ck2", Some("2")),
            ]
        );
        assert_eq!(
            listing.updates,
            [Update {
                name: name("php"),
                installed: version("8.5.13-ck3"),
                newest: version("8.5.13-20261227-02"),
                newest_installed: false,
                kind: UpdateKind::Rebuild,
                changes: vec![
                    change("8.5.13-20261227-02", "8.5.13", "2026-12-27 #2", true, None),
                    change("8.5.13-20261227-01", "8.5.13", "2026-12-27", true, None),
                ],
            }]
        );
        let has_package = here.os == Os::Linux && here.arch == Arch::X86_64;
        assert_eq!(
            listing.app.map(|app| app.version),
            has_package.then(|| "999.0.0".to_owned())
        );

        // Installed dated: a later `-ck<N>` of the same version is older.
        let fixture = Fixture::new(json!([
            runtime_for(here, "php", "8.5.13-20261227-01", b"dated"),
            runtime_for(here, "php", "8.5.13-ck4", b"ck4"),
        ]));
        fixture.install_folder("php", "8.5.13-20261227-01");
        assert!(fixture.listing(NOW).updates.is_empty());

        // The first dated build of a new upstream version is no rebuild.
        let fixture = Fixture::new(json!([runtime_for(
            here,
            "php",
            "8.5.14-20270110-01",
            b"dated"
        ),]));
        fixture.install_folder("php", "8.5.13-ck3");
        let updates = fixture.listing(NOW).updates;
        assert_eq!(updates[0].kind, UpdateKind::Upstream);
        assert!(!updates[0].changes[0].rebuild);
    }

    #[test]
    fn no_cache_is_no_listing() {
        let root = TempDir::new("listing");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        let key = TestKey::generate();
        let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
        assert!(cached_listing(&paths, &trust, at(NOW)).unwrap().is_none());
    }
}
