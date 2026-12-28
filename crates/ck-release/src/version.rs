//! Release-version rules on top of the app's own ordering
//! (`ck_core::version`): which versions the app can order, the guard that
//! keeps dated builds (`X.Y.Z-YYYYMMDD-NN`) out of the catalog until it
//! offers an app that reads them, and the next dated version of a runtime.

use std::fs;
use std::path::{Path, PathBuf};

use ck_core::catalog::schema::{
    AppVersion, Payload, Runtime, RuntimeName, RuntimeVersion, parse_app_version,
};
use ck_core::version::{Build, PatchVersion};
use time::Date;

use crate::{Error, Result, lock};

/// The first app version that reads dated builds.
pub const DATED_APP_FLOOR: AppVersion = (1, 0, 0);

/// More builds than this on one day need another day.
const MAX_BUILDS_PER_DAY: u8 = 99;

/// Whether `version` is a dated build, `X.Y.Z-YYYYMMDD-NN`.
pub fn is_dated(version: &RuntimeVersion) -> bool {
    PatchVersion::parse(version.as_str())
        .is_some_and(|parsed| matches!(parsed.build(), Build::Dated { .. }))
}

/// Refuses a runtime the app cannot order: an app would never offer it as
/// an update, and could not tell which version folder is newest.
pub fn check_orderable(payload: &Payload) -> Result<()> {
    for runtime in &payload.runtimes {
        orderable(&runtime.name, &runtime.version)?;
    }
    Ok(())
}

/// [`check_orderable`] for one version.
pub fn check_version_orderable(name: &RuntimeName, version: &RuntimeVersion) -> Result<()> {
    orderable(name, version).map(|_| ())
}

/// Every release of ours carries a build part; a bare upstream version is
/// the official archive, never a catalog entry.
fn orderable(name: &RuntimeName, version: &RuntimeVersion) -> Result<PatchVersion> {
    PatchVersion::parse(version.as_str())
        .filter(|parsed| parsed.build() != Build::None)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "{name} {version} is not a version the app can order (three or four dotted \
                 numbers, then -ck<N> or -YYYYMMDD-NN), so no app would ever offer it"
            ))
        })
}

/// Refuses a dated build whose date is after tomorrow (UTC) on `today`: a
/// mistyped future date would outrank every correctly dated rebuild until
/// that day. One day of slack covers a build made before midnight UTC
/// elsewhere. A `-ckN` build passes.
pub fn check_not_future(name: &RuntimeName, version: &RuntimeVersion, today: Date) -> Result<()> {
    let Some(Build::Dated { date, .. }) =
        PatchVersion::parse(version.as_str()).map(|parsed| parsed.build())
    else {
        return Ok(());
    };
    let Some(tomorrow) = today.next_day() else {
        return Ok(());
    };
    if date <= date_number(tomorrow)? {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "{name} {version} is dated {}, after today ({}, UTC): a build is dated the day it is \
         made; ck-release version next {name} [<line>] prints today's",
        day_text(date),
        day_text(date_number(today)?)
    )))
}

/// The app entry may stay or move forward, never back: an older entry
/// would never be offered to an app that has the newer one. No entry on
/// either side passes (`withdraw app` drops it).
pub fn check_app_forward(new: &Payload, previous: Option<&Payload>) -> Result<()> {
    // `schema::parse` refuses an app version that does not parse.
    let version = |payload: &Payload| {
        let app = payload.app.as_ref()?;
        Some((parse_app_version(&app.version)?, app.version.clone()))
    };
    match (version(new), previous.and_then(version)) {
        (Some((new, new_text)), Some((old, old_text))) if new < old => {
            Err(Error::Invalid(format!(
                "the app entry {new_text} is older than the previous catalog's {old_text}; an \
                 app release only moves forward"
            )))
        }
        _ => Ok(()),
    }
}

/// YYYY-MM-DD for a YYYYMMDD number.
fn day_text(date: u32) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date / 10_000,
        date / 100 % 100,
        date % 100
    )
}

/// Passes when `new` holds no dated runtime, or `previous` holds one
/// already, or `new` offers an app at [`DATED_APP_FLOOR`] or newer: older
/// apps cannot read a dated build, so the update that can must be on offer
/// before the first one.
pub fn check_dated_guard(new: &Payload, previous: Option<&Payload>) -> Result<()> {
    let Some(dated) = first_dated(new) else {
        return Ok(());
    };
    if previous.is_some_and(|previous| first_dated(previous).is_some()) || offers_floor(new) {
        return Ok(());
    }
    let has = new
        .app
        .as_ref()
        .map_or_else(|| "no app entry".to_owned(), |app| app.version.clone());
    Err(Error::Invalid(format!(
        "{} {} would be the first dated build in the catalog, and apps older than {floor} \
         cannot read one: the catalog must offer the app update first, an app entry of \
         {floor} or newer (this payload has {has})",
        dated.name,
        dated.version,
        floor = floor_text()
    )))
}

/// The preview of [`check_dated_guard`] before a release starts: passes
/// when `version` is not dated, or `catalog` holds a dated runtime, or
/// `catalog` offers an app at [`DATED_APP_FLOOR`] or newer.
pub fn check_dated_ready(
    name: &RuntimeName,
    version: &RuntimeVersion,
    catalog: &Payload,
) -> Result<()> {
    if !is_dated(version) || first_dated(catalog).is_some() || offers_floor(catalog) {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "{name} {version} is a dated build, and the catalog does not offer app {floor} or newer \
         yet: release the app first (./release.sh desktop --release <x.y.z>)",
        floor = floor_text()
    )))
}

/// `version` must parse and be newer than every catalog version of its
/// line: the PHP minor line for `php`, the whole runtime for any other
/// name. A version that is not newer is never offered as an update.
pub fn check_newer(name: &RuntimeName, version: &RuntimeVersion, catalog: &Payload) -> Result<()> {
    let parsed = orderable(name, version)?;
    let is_php = name.as_str() == "php";
    let newest = catalog
        .runtimes
        .iter()
        .filter(|runtime| runtime.name == *name)
        .filter_map(|runtime| {
            PatchVersion::parse(runtime.version.as_str()).map(|other| (other, &runtime.version))
        })
        .filter(|(other, _)| !is_php || other.major_minor() == parsed.major_minor())
        .max_by(|(a, _), (b, _)| a.cmp(b));
    let Some((newest, newest_text)) = newest else {
        return Ok(());
    };
    if parsed > newest {
        return Ok(());
    }
    let (scope, line) = if is_php {
        let line = parsed.line();
        (format!("PHP {line}"), format!(" {line}"))
    } else {
        (name.to_string(), String::new())
    };
    Err(Error::Invalid(format!(
        "{name} {version} is not newer than {newest_text}, the newest {scope} version in the \
         catalog, so no app would offer it; ck-release version next {name}{line} prints the \
         next one"
    )))
}

/// The next dated version of `name` at `upstream` (such as `8.5.13`):
/// `<upstream>-<today as YYYYMMDD>-NN`, where NN is one more than the
/// highest build of that name, upstream version and day in `catalog` and in
/// `current`, or 01. The result must pass [`check_newer`].
pub fn next(
    name: &RuntimeName,
    upstream: &str,
    current: Option<&RuntimeVersion>,
    catalog: &Payload,
    today: Date,
) -> Result<RuntimeVersion> {
    let base = PatchVersion::parse(upstream)
        .filter(|parsed| parsed.build() == Build::None)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "{name}: {upstream:?} is not an upstream version (three or four dotted numbers)"
            ))
        })?;
    let date = date_number(today)?;
    let highest = catalog
        .runtimes
        .iter()
        .filter(|runtime| runtime.name == *name)
        .map(|runtime| &runtime.version)
        .chain(current)
        .filter_map(|version| PatchVersion::parse(version.as_str()))
        .filter(|parsed| parsed.same_upstream(&base))
        .filter_map(|parsed| match parsed.build() {
            Build::Dated { date: day, number } if day == date => Some(number),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    if highest >= MAX_BUILDS_PER_DAY {
        return Err(Error::Invalid(format!(
            "{MAX_BUILDS_PER_DAY} builds of {name} {upstream} are dated {date:08} already"
        )));
    }
    let version = RuntimeVersion::new(format!("{upstream}-{date:08}-{:02}", highest + 1))?;
    if !is_dated(&version) {
        return Err(Error::Invalid(format!(
            "{name} {version} does not read back as a dated build"
        )));
    }
    check_newer(name, &version, catalog)?;
    Ok(version)
}

/// The committed payload, `catalog/payload-v1.json` in this repository;
/// `--catalog` overrides it.
pub fn default_catalog_path() -> PathBuf {
    lock::default_lock_path().with_file_name("payload-v1.json")
}

/// `build/<name>/version` in this repository: the whole release version of
/// a runtime other than PHP.
pub fn version_file(name: &RuntimeName) -> PathBuf {
    // The lock sits in `catalog/`; `build/` is its sibling.
    lock::default_lock_path()
        .with_file_name("..")
        .join("build")
        .join(name.as_str())
        .join("version")
}

/// Reads a version file: one release version and a line feed. Returns the
/// upstream part (before the first `-`) and the whole version.
pub fn read_version_file(path: &Path) -> Result<(String, RuntimeVersion)> {
    let text = fs::read_to_string(path).map_err(|e| Error::io("read", path, e))?;
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let version = RuntimeVersion::new(line)
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let upstream = line.split('-').next().unwrap_or(line).to_owned();
    Ok((upstream, version))
}

/// YYYYMMDD as a number, the form `Build::Dated` holds.
fn date_number(date: Date) -> Result<u32> {
    let year = u32::try_from(date.year())
        .ok()
        .filter(|year| (1..=9999).contains(year))
        .ok_or_else(|| Error::Invalid(format!("the year {} is not 1 to 9999", date.year())))?;
    Ok(year * 10_000 + u32::from(u8::from(date.month())) * 100 + u32::from(date.day()))
}

fn first_dated(payload: &Payload) -> Option<&Runtime> {
    payload
        .runtimes
        .iter()
        .find(|runtime| is_dated(&runtime.version))
}

fn offers_floor(payload: &Payload) -> bool {
    payload
        .app
        .as_ref()
        .and_then(|app| parse_app_version(&app.version))
        .is_some_and(|version| version >= DATED_APP_FLOOR)
}

fn floor_text() -> String {
    let (major, minor, patch) = DATED_APP_FLOOR;
    format!("{major}.{minor}.{patch}")
}

#[cfg(test)]
mod tests {
    use ck_core::catalog::schema::{App, SCHEMA};
    use time::Month;

    use super::*;

    fn name(text: &str) -> RuntimeName {
        RuntimeName::new(text).unwrap()
    }

    fn version(text: &str) -> RuntimeVersion {
        RuntimeVersion::new(text).unwrap()
    }

    /// A payload listing `runtimes` as (name, version), and an app entry
    /// of `app`. These rules read only names and versions.
    fn catalog(runtimes: &[(&str, &str)], app: Option<&str>) -> Payload {
        Payload {
            schema: SCHEMA,
            sequence: 12,
            expires: 4_102_444_800,
            runtimes: runtimes
                .iter()
                .map(|&(runtime, text)| Runtime {
                    name: name(runtime),
                    version: version(text),
                    license: "MIT".to_owned(),
                    notes: None,
                    artifacts: Vec::new(),
                })
                .collect(),
            app: app.map(|text| App {
                version: text.to_owned(),
                notes: "Notes.".to_owned(),
                artifacts: Vec::new(),
            }),
        }
    }

    fn day(year: i32, month: Month, day: u8) -> Date {
        Date::from_calendar_date(year, month, day).unwrap()
    }

    fn refused(result: Result<impl std::fmt::Debug>, reason: &str, case: &str) {
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }

    #[test]
    fn the_shared_release_version_fixture_agrees_with_the_apps_parser() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../build/php/tests/fixtures/release-versions.tsv");
        let text =
            fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let (mut ok, mut bad) = (0, 0);
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let [verdict, count, text] = fields[..] else {
                panic!("{line:?} is not <ok|bad><TAB><3|4><TAB><version>");
            };
            let count: usize = count.parse().unwrap();
            // "ok": a release version of ours, with `count` dotted numbers
            // and a build part.
            let ours = PatchVersion::parse(text).is_some_and(|parsed| {
                parsed.build() != Build::None && parsed.upstream().split('.').count() == count
            });
            match verdict {
                "ok" => {
                    ok += 1;
                    assert!(
                        ours,
                        "{text} should be a release version of {count} numbers"
                    );
                }
                "bad" => {
                    bad += 1;
                    assert!(
                        !ours,
                        "{text} should not be a release version of {count} numbers"
                    );
                }
                other => panic!("{other:?} is not ok or bad"),
            }
        }
        assert!(
            ok > 0 && bad > 0,
            "the fixture has {ok} ok and {bad} bad rows"
        );
    }

    #[test]
    fn next_dates_today_and_counts_the_builds_of_that_day() {
        let today = day(2026, Month::December, 27);
        let php = name("php");
        let nginx = name("nginx");
        let empty = catalog(&[("php", "8.5.13-ck3")], None);
        let cases = [
            (
                "the first build of the day",
                &php,
                "8.5.13",
                None,
                empty.clone(),
                "8.5.13-20261227-01",
            ),
            (
                "one more than the catalog's build of the day",
                &php,
                "8.5.13",
                None,
                catalog(&[("php", "8.5.13-20261227-01")], None),
                "8.5.13-20261227-02",
            ),
            (
                "one more than the current version's build of the day",
                &php,
                "8.5.13",
                Some(version("8.5.13-20261227-04")),
                empty.clone(),
                "8.5.13-20261227-05",
            ),
            (
                "another day's build does not count",
                &php,
                "8.5.13",
                Some(version("8.5.13-20261226-07")),
                catalog(&[("php", "8.5.13-20261226-03")], None),
                "8.5.13-20261227-01",
            ),
            (
                "another upstream version's build does not count",
                &php,
                "8.5.14",
                None,
                catalog(&[("php", "8.5.13-20261227-03")], None),
                "8.5.14-20261227-01",
            ),
            (
                "another name's build does not count",
                &nginx,
                "1.30.8",
                None,
                catalog(
                    &[("php", "1.30.8-20261227-03"), ("nginx", "1.30.8-ck2")],
                    None,
                ),
                "1.30.8-20261227-01",
            ),
            (
                "four numbers",
                &name("mysql"),
                "8.4.13.1",
                Some(version("8.4.13.1-ck1")),
                catalog(&[("mysql", "8.4.13.1-ck1")], None),
                "8.4.13.1-20261227-01",
            ),
        ];
        for (case, runtime, upstream, current, payload, expected) in cases {
            let next = next(runtime, upstream, current.as_ref(), &payload, today)
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(next.as_str(), expected, "{case}");
        }

        refused(
            next(
                &php,
                "8.5.13",
                None,
                &catalog(&[("php", "8.5.13-20261227-99")], None),
                today,
            ),
            "99 builds of php 8.5.13 are dated 20261227 already",
            "past 99",
        );
        refused(
            next(
                &php,
                "8.5.12",
                None,
                &catalog(&[("php", "8.5.13-ck3")], None),
                today,
            ),
            "is not newer than 8.5.13-ck3",
            "an upstream older than the catalog's",
        );
        for upstream in ["8.5", "8.5.13-ck1", "v8.5.13"] {
            refused(
                next(&php, upstream, None, &empty, today),
                "is not an upstream version",
                upstream,
            );
        }
    }

    #[test]
    fn check_newer_compares_a_php_line_or_a_whole_runtime() {
        let payload = catalog(
            &[
                ("php", "8.4.16-ck1"),
                ("php", "8.5.13-ck3"),
                ("nginx", "1.30.8-ck1"),
                ("nginx", "1.30.8-ck2"),
            ],
            None,
        );
        for (runtime, text) in [
            ("php", "8.5.13-ck4"),
            ("php", "8.5.13-20261227-01"),
            ("php", "8.4.16-20261227-01"),
            // A line not in the catalog yet.
            ("php", "8.3.29-ck1"),
            ("nginx", "1.30.8-20261227-01"),
            ("nginx", "1.31.0-ck1"),
            ("valkey", "9.2.2-ck1"),
        ] {
            check_newer(&name(runtime), &version(text), &payload)
                .unwrap_or_else(|error| panic!("{runtime} {text}: {error}"));
        }
        let cases = [
            (
                "php",
                "8.5.13-ck3",
                "php 8.5.13-ck3 is not newer than 8.5.13-ck3, the newest PHP 8.5 version in the \
                 catalog, so no app would offer it; ck-release version next php 8.5 prints the \
                 next one",
            ),
            ("php", "8.4.15-20261227-01", "the newest PHP 8.4 version"),
            (
                "nginx",
                "1.30.8-ck1",
                "nginx 1.30.8-ck1 is not newer than 1.30.8-ck2, the newest nginx version in the \
                 catalog, so no app would offer it; ck-release version next nginx prints the \
                 next one",
            ),
            (
                "nginx",
                "1.30.8",
                "nginx 1.30.8 is not a version the app can order",
            ),
            ("php", "8.5.13-x1", "is not a version the app can order"),
        ];
        for (runtime, text, reason) in cases {
            refused(
                check_newer(&name(runtime), &version(text), &payload),
                reason,
                text,
            );
        }
    }

    #[test]
    fn check_dated_ready_waits_for_an_app_that_reads_dated_builds() {
        let php = name("php");
        let dated = version("8.5.13-20261227-01");
        for (case, payload) in [
            (
                "the catalog offers 1.0.0",
                catalog(&[("php", "8.5.13-ck3")], Some("1.0.0")),
            ),
            (
                "the catalog offers a newer app",
                catalog(&[("php", "8.5.13-ck3")], Some("1.2.0")),
            ),
            (
                "the catalog holds a dated build already",
                catalog(&[("nginx", "1.30.8-20261226-01")], None),
            ),
        ] {
            check_dated_ready(&php, &dated, &payload)
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        }
        let old_app = catalog(&[("php", "8.5.13-ck3")], Some("0.3.1"));
        check_dated_ready(&php, &version("8.5.13-ck4"), &old_app).unwrap();
        for (case, payload) in [
            ("an old app", old_app),
            ("no app", catalog(&[("php", "8.5.13-ck3")], None)),
        ] {
            refused(
                check_dated_ready(&php, &dated, &payload),
                "php 8.5.13-20261227-01 is a dated build, and the catalog does not offer app \
                 1.0.0 or newer yet: release the app first (./release.sh desktop --release \
                 <x.y.z>)",
                case,
            );
        }
    }

    #[test]
    fn the_dated_guard_and_the_orderable_rule() {
        let dated = [("php", "8.5.13-20261227-01")];
        let plain = [("php", "8.5.13-ck3")];
        let passes = [
            ("no dated runtime", catalog(&plain, None), None),
            (
                "the previous catalog holds one",
                catalog(&dated, None),
                Some(catalog(&[("nginx", "1.30.8-20261220-01")], None)),
            ),
            ("app 1.0.0", catalog(&dated, Some("1.0.0")), None),
        ];
        for (case, new, previous) in passes {
            check_dated_guard(&new, previous.as_ref())
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        }
        refused(
            check_dated_guard(
                &catalog(&dated, Some("0.3.1")),
                Some(&catalog(&plain, None)),
            ),
            "php 8.5.13-20261227-01 would be the first dated build in the catalog, and apps \
             older than 1.0.0 cannot read one: the catalog must offer the app update first, an \
             app entry of 1.0.0 or newer (this payload has 0.3.1)",
            "an old app",
        );
        refused(
            check_dated_guard(&catalog(&dated, None), None),
            "(this payload has no app entry)",
            "no app",
        );

        check_orderable(&catalog(
            &[("php", "8.5.13-ck3"), ("mysql", "8.4.13.1-ck1")],
            None,
        ))
        .unwrap();
        refused(
            check_orderable(&catalog(&[("php", "8.5.13-ck3"), ("php", "8.5-ck1")], None)),
            "php 8.5-ck1 is not a version the app can order",
            "two numbers",
        );
        refused(
            check_orderable(&catalog(&[("php", "8.5.13-ck3"), ("php", "8.5.13")], None)),
            "php 8.5.13 is not a version the app can order",
            "no build part",
        );
    }

    #[test]
    fn check_not_future_allows_a_build_dated_today_or_tomorrow() {
        let today = day(2026, Month::December, 31);
        let php = name("php");
        for text in ["8.5.13-20261231-01", "8.5.13-20270101-01", "8.5.13-ck9"] {
            check_not_future(&php, &version(text), today)
                .unwrap_or_else(|error| panic!("{text}: {error}"));
        }
        refused(
            check_not_future(&php, &version("8.5.13-20270102-01"), today),
            "php 8.5.13-20270102-01 is dated 2027-01-02, after today (2026-12-31, UTC): a build \
             is dated the day it is made; ck-release version next php [<line>] prints today's",
            "two days ahead",
        );
    }
}
