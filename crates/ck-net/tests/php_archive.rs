//! T3 and T4: an archive packed by ck-release, listed in a payload built by
//! ck-release and signed with a throwaway key, is refreshed and installed
//! through ck-core over loopback, in an isolated profile.
//!
//! - T3 packs a small fixture tree. Nothing installed is run.
//! - T4 (`#[ignore]`, CI only) installs a real PHP build, named by
//!   `CK_PHP_ARCHIVE` and `CK_PHP_DESCRIPTOR`, into a path with a space, then
//!   runs it from there with a cleared environment (`support/php.rs`). Then
//!   it generates the profile's configs through ck-core and checks that
//!   `php -c <the generated ini> -m` lists the build's default extensions.
//!   Then the runtime settings on the real build: the defaults the window
//!   shows are PHP's own, an extension switched in the PHP settings store
//!   changes `php -m`, the contract keys win over a directive, and the
//!   apply check (`php_settings::php_check`) passes a clean ini and fails a
//!   directive PHP warns about. It refuses to run unless `CI` or
//!   `GITHUB_ACTIONS` is set.
//!
//! Debug builds on Linux and macOS only: the policy of a release build
//! refuses plain HTTP to loopback, and `pack` runs on Unix only.
#![cfg(all(debug_assertions, unix))]

#[path = "support/php.rs"]
mod php;
#[path = "support/server.rs"]
mod server;
#[path = "../../ck-core/tests/support/signing.rs"]
mod signing;

use std::env;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ck_core::catalog::refresh;
use ck_core::catalog::schema::{Platform, RuntimeName, RuntimeVersion};
use ck_core::catalog::trust::{SIGNING_CONTEXT, Trust};
use ck_core::config;
use ck_core::download::policy::TransportPolicy;
use ck_core::install::{self, InstallOutcome, install};
use ck_core::layout;
use ck_core::paths::{Paths, Profile};
use ck_core::php_settings::{self, ErrorReporting, ExtensionClass, PhpIni, PhpSettings};
use ck_net::HttpTransport;
use ck_release::pack::{PackSpec, pack};
use ck_release::payload::{self, PayloadSpec};
use ck_release::{Descriptor, asset_file_name};

use server::{Reply, TestServer};
use signing::TestKey;

/// How long the signed catalog stays valid.
const VALID_FOR: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// The fixture tree: path, bytes, the mode it is created with, and the mode
/// it must land with. The "programs" are inert bytes, never run.
const FILES: [(&str, &[u8], u32, u32); 5] = [
    ("bin/php", b"#!/bin/sh\nexit 1\n", 0o700, 0o755),
    (
        "ck-runtime.json",
        b"{\"version\": \"8.5.12-ck1\"}\n",
        0o600,
        0o644,
    ),
    ("etc/ssl/cert.pem", b"not a real bundle\n", 0o664, 0o644),
    ("ext/opcache.so", b"inert bytes\n", 0o755, 0o755),
    ("lib/libz.so.1", b"inert bytes\n", 0o644, 0o644),
];

/// Every folder the fixture has; `licenses` is empty.
const FOLDERS: [&str; 6] = ["bin", "etc", "etc/ssl", "ext", "lib", "licenses"];

// T3
#[test]
fn a_packed_tree_installs_through_a_signed_catalog_with_normal_modes() {
    let root = TempRoot::create("ck-net-php");
    let tree = root.path().join("tree");
    for (name, contents, mode, _) in FILES {
        let path = tree.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    }
    let licenses = tree.join("licenses");
    fs::create_dir(&licenses).unwrap();
    fs::set_permissions(&licenses, Permissions::from_mode(0o700)).unwrap();

    let spec = PackSpec {
        name: RuntimeName::new("php").unwrap(),
        version: RuntimeVersion::new("8.5.12-ck1").unwrap(),
        platform: Platform::current().expect("a v1 computer"),
        license: "PHP-3.01".to_owned(),
    };
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let archive = out.join(asset_file_name(&spec.name, &spec.version, spec.platform));
    let descriptor = pack(&tree, &archive, &spec).unwrap();

    let (dir, _) = install_packed(root.path(), &archive, &descriptor);
    for (name, contents, _, mode) in FILES {
        let path = dir.join(name);
        assert_eq!(fs::read(&path).unwrap(), contents, "{}", path.display());
        assert_eq!(mode_of(&path), mode, "{}", path.display());
    }
    for folder in FOLDERS {
        let path = dir.join(folder);
        assert!(path.is_dir(), "{}", path.display());
        assert_eq!(mode_of(&path), 0o755, "{}", path.display());
    }
}

// T4
#[test]
#[ignore = "CI only: needs a real PHP archive in CK_PHP_ARCHIVE and CK_PHP_DESCRIPTOR"]
fn a_real_php_archive_installs_into_a_path_with_a_space_and_runs_there() {
    // First of all, so `--ignored` never runs a downloaded PHP on a
    // developer machine.
    php::require_ci();
    let archive = required_path("CK_PHP_ARCHIVE");
    let descriptor = Descriptor::read(&required_path("CK_PHP_DESCRIPTOR")).unwrap();
    assert_eq!(
        Some(descriptor.platform()),
        Platform::current(),
        "the archive is for another computer"
    );
    let root = TempRoot::create("ck net-php");

    let (dir, took) = install_packed(root.path(), &archive, &descriptor);
    eprintln!(
        "installing {} {} ({} bytes) took {took:?}",
        descriptor.name, descriptor.version, descriptor.size
    );
    assert!(dir.to_string_lossy().contains(' '), "{}", dir.display());

    let patch = descriptor.version.as_str().split('-').next().unwrap();
    php::check_installed(&dir, patch, env::var_os("CK_PHP_SMOKE").as_deref());

    // The ini the app's PHP-FPM starts with loads the default set alone.
    let paths = profile(root.path());
    let installed = install::installed(&paths).unwrap();
    config::generate(&paths, &installed, &[]).unwrap();
    let line = patch.splitn(3, '.').take(2).collect::<Vec<_>>().join(".");
    let ini = paths.config_dir().join(format!("php-{line}.ini"));
    check_default_extensions(&dir, &ini);

    check_runtime_settings(&paths, &dir, &line);
}

/// The runtime settings against the real build, in one profile: each case
/// saves through the PHP settings store, renders through `config::generate`
/// and runs the line's own binaries.
fn check_runtime_settings(paths: &Paths, root: &Path, line: &str) {
    // (d) Nothing set: the window's defaults are what PHP runs with.
    save_and_render(paths, line, &PhpSettings::default());
    let target = check_target(paths, line);
    check_defaults(root, &target.ini, line);

    // (a) An optional extension on and a default one off show in `php -m`,
    // and the apply check passes the rendered ini.
    let info = php_settings::info(paths, line).unwrap();
    let pick = |class: ExtensionClass, preferred: &[&str]| -> String {
        let names: Vec<&str> = info
            .extensions
            .iter()
            .filter(|ext| ext.class == class)
            .map(|ext| ext.name.as_str())
            .collect();
        // A leaf, so no other extension warns that it is missing.
        preferred
            .iter()
            .find(|name| names.contains(name))
            .map(|name| (*name).to_owned())
            .unwrap_or_else(|| {
                panic!("the build has none of {preferred:?} as {class:?}: {names:?}")
            })
    };
    let optional = pick(ExtensionClass::Optional, &["soap", "sockets"]);
    let default = pick(ExtensionClass::Default, &["exif", "sodium"]);
    let mut toggled = PhpSettings::default();
    toggled.extensions.enable.insert(optional.clone());
    toggled.extensions.disable.insert(default.clone());
    save_and_render(paths, line, &toggled);
    let target = check_target(paths, line);
    assert!(target.extensions.contains(&optional), "{target:?}");
    assert!(!target.extensions.contains(&default), "{target:?}");
    target.run().unwrap_or_else(|error| {
        panic!("the apply check refused {}: {error}", target.ini.display())
    });
    let modules = php_modules(root, &target.ini);
    assert!(
        modules.contains(&optional),
        "{optional} is not loaded: {modules:?}"
    );
    assert!(
        !modules.contains(&default),
        "{default} is still loaded: {modules:?}"
    );

    // (c) The contract keys come after the directives, so ours win, also
    // after the accepted forms of `$` and a trailing comment. The refused
    // forms would leave a quote open in PHP's scanner and swallow them.
    for refused in [
        "x = $' '",
        "x = $\" \"",
        "x = $\\' '",
        "x = ${a",
        "x = \"${a\"",
    ] {
        assert!(
            php_settings::check_directives(refused).is_err(),
            "{refused:?} was accepted"
        );
    }
    let directive = PhpSettings {
        directives: "extension_dir = /elsewhere\n\
                     user_agent = \"ck ${HOME} $5\" ; a trailing 'comment'"
            .to_owned(),
        ..PhpSettings::default()
    };
    save_and_render(paths, line, &directive);
    let target = check_target(paths, line);
    let output = run_php(
        root,
        &[
            "-n".as_ref(),
            "-c".as_ref(),
            target.ini.as_os_str(),
            "-r".as_ref(),
            "echo ini_get('extension_dir');".as_ref(),
        ],
    );
    assert_clean(&output, "reading extension_dir");
    let ext = root.join("ext");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        ext.to_str().expect("a UTF-8 install path"),
        "a directive overrode the contract's extension_dir"
    );
    target.run().unwrap_or_else(|error| {
        panic!("the apply check refused {}: {error}", target.ini.display())
    });

    // (b) PHP exits 0 on a bad value and only warns, so the check must fail
    // whenever PHP says anything. The CLI prints startup warnings on stdout
    // (display_errors goes to STDOUT there), so a complaint is either any
    // stderr or a non-module line on stdout. PHP 8.2 and later warn on an
    // invalid quantity (`zend_ini_parse_uquantity_warn`); older lines read it
    // as 0 through `zend_atol`, so there only the check's agreement with
    // PHP's own output is required.
    let warned = PhpSettings {
        directives: "memory_limit = abc".to_owned(),
        ..PhpSettings::default()
    };
    save_and_render(paths, line, &warned);
    let target = check_target(paths, line);
    let output = run_php(
        root,
        &[
            "-n".as_ref(),
            "-c".as_ref(),
            target.ini.as_os_str(),
            "-m".as_ref(),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let complained = !stderr.trim().is_empty() || stdout.contains("Warning:");
    let verdict = target.run();
    eprintln!("PHP {line} with memory_limit = abc: complained {complained}, check {verdict:?}");
    if warns_on_bad_quantity(line) {
        assert!(complained, "PHP {line} did not warn on memory_limit = abc");
    }
    assert_eq!(
        verdict.is_err(),
        complained,
        "the apply check disagrees with PHP's own output"
    );
    save_and_render(paths, line, &PhpSettings::default());
}

/// Whether `line` (`major.minor`) is 8.2 or later.
fn warns_on_bad_quantity(line: &str) -> bool {
    let mut parts = line.split('.').map(|part| part.parse::<u32>().unwrap());
    (parts.next().unwrap(), parts.next().unwrap()) >= (8, 2)
}

/// Stores `settings` for `line` and renders the profile's configs again.
fn save_and_render(paths: &Paths, line: &str, settings: &PhpSettings) {
    php_settings::save(paths, line, settings).unwrap();
    let installed = install::installed(paths).unwrap();
    config::generate(paths, &installed, &[]).unwrap();
}

fn check_target(paths: &Paths, line: &str) -> php_settings::PhpCheckTarget {
    php_settings::check_target(paths, line)
        .unwrap()
        .unwrap_or_else(|| panic!("PHP {line} is not installed"))
}

/// Checks `PhpIni::defaults()`, what the window shows for an unset field,
/// against the build run on the generated ini with nothing set. FPM is
/// asked, because the CLI forces `max_execution_time=0` and
/// `display_errors=1`: `php-fpm -c <ini> -i` prints its settings as text
/// and exits before it reads a pool. `error_reporting` has no ini value
/// (`no value`), so the level is read with `error_reporting()`.
fn check_defaults(root: &Path, ini: &Path, line: &str) {
    let output = Command::new(root.join("bin").join("php-fpm"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root)
        .arg("-c")
        .arg(ini)
        .arg("-i")
        .output()
        .unwrap();
    assert_clean(&output, "php-fpm -i");
    let info = String::from_utf8_lossy(&output.stdout);
    // `key => local value => master value`
    let value = |key: &str| -> String {
        info.lines()
            .find_map(|row| {
                let mut columns = row.split(" => ");
                (columns.next() == Some(key)).then(|| columns.next().unwrap_or("").to_owned())
            })
            .unwrap_or_else(|| panic!("php-fpm -i does not list {key}"))
    };
    let on = |flag: Option<bool>| if flag.unwrap() { "On" } else { "Off" }.to_owned();
    let defaults = PhpIni::defaults();
    let expected = [
        (
            "memory_limit",
            format!("{}M", defaults.memory_limit_mb.unwrap()),
        ),
        (
            "upload_max_filesize",
            format!("{}M", defaults.upload_max_filesize_mb.unwrap()),
        ),
        (
            "post_max_size",
            format!("{}M", defaults.post_max_size_mb.unwrap()),
        ),
        (
            "max_execution_time",
            defaults.max_execution_time.unwrap().to_string(),
        ),
        (
            "max_input_vars",
            defaults.max_input_vars.unwrap().to_string(),
        ),
        ("display_errors", on(defaults.display_errors)),
        ("short_open_tag", on(defaults.short_open_tag)),
        ("opcache.enable", on(defaults.opcache_enable)),
        ("date.timezone", defaults.date_timezone.clone().unwrap()),
    ];
    for (key, expected) in expected {
        assert_eq!(value(key), expected, "PHP {line}'s built-in {key}");
    }

    let output = run_php(
        root,
        &[
            "-n".as_ref(),
            "-c".as_ref(),
            ini.as_os_str(),
            "-r".as_ref(),
            "echo error_reporting() === E_ALL ? 'E_ALL' : error_reporting();".as_ref(),
        ],
    );
    assert_clean(&output, "reading error_reporting");
    let level = String::from_utf8_lossy(&output.stdout);
    assert_eq!(defaults.error_reporting, Some(ErrorReporting::All));
    if line.starts_with("7.") {
        // PHP 7's built-in level leaves out notices, strict and deprecated
        // (E_ALL since PHP 8), which the window's one default cannot say.
        eprintln!("PHP {line}'s built-in error_reporting is {level}, not E_ALL");
    } else {
        assert_eq!(level, "E_ALL", "PHP {line}'s built-in error_reporting");
    }
}

/// The modules `php -n -c <ini> -m` lists, as the manifest names them.
fn php_modules(root: &Path, ini: &Path) -> Vec<String> {
    let output = run_php(
        root,
        &["-n".as_ref(), "-c".as_ref(), ini.as_os_str(), "-m".as_ref()],
    );
    assert_clean(&output, "php -m");
    module_names(&String::from_utf8_lossy(&output.stdout))
}

/// `bin/php` from `root`, with an empty environment except `PATH`.
fn run_php(root: &Path, args: &[&OsStr]) -> Output {
    Command::new(root.join("bin").join("php"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

/// Exit 0 and nothing on stderr.
fn assert_clean(output: &Output, what: &str) {
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{what}: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `php -m`'s lines as the smoke test reads them: lower case, opcache by
/// its module name.
fn module_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(|line| match line {
            "Zend OPcache" => "opcache".to_owned(),
            line => line.to_lowercase(),
        })
        .collect()
}

/// Runs `bin/php -c <ini> -m` from `root` with an empty environment except
/// `PATH`, and checks that it starts cleanly and lists every default
/// extension the build's `ck-runtime.json` names.
fn check_default_extensions(root: &Path, ini: &Path) {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("ck-runtime.json")).unwrap()).unwrap();
    let defaults: Vec<&str> = manifest["extensions"]["default"]
        .as_array()
        .expect("the manifest lists the default extensions")
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert!(
        !defaults.is_empty(),
        "the manifest lists no default extension"
    );

    let output = Command::new(root.join("bin").join("php"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root)
        .arg("-c")
        .arg(ini)
        .arg("-m")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && !format!("{stdout}{stderr}").contains("PHP Startup"),
        "php -c {} -m: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        ini.display(),
        output.status
    );
    let listed = module_names(&stdout);
    for name in defaults {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name} is not loaded by {}:\n{stdout}",
            ini.display()
        );
    }
}

/// Builds a payload from `descriptor` under a loopback release prefix, signs
/// the bytes `payload::write` wrote, serves the catalog and `archive`, then
/// refreshes and installs in an isolated profile under `root`. Returns the
/// version's folder and how long the install took.
fn install_packed(root: &Path, archive: &Path, descriptor: &Descriptor) -> (PathBuf, Duration) {
    let paths = profile(root);
    layout::ensure(&paths).unwrap();
    // `refresh`, `install` and the payload's URL check share this policy.
    let policy = TransportPolicy::current(paths.profile);

    let server = TestServer::start();
    let now = SystemTime::now();
    let expires = (now + VALID_FOR)
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let prefix = server.url("/releases/download/");
    let spec = PayloadSpec {
        prefix: &prefix,
        sequence: 1,
        expires,
        notes: None,
    };
    let payload_path = root.join("payload.json");
    payload::write(
        &payload::assemble(std::slice::from_ref(descriptor), &spec, &policy).unwrap(),
        &payload_path,
    )
    .unwrap();
    let key = TestKey::generate();
    let envelope = key.sign(SIGNING_CONTEXT, &fs::read(&payload_path).unwrap());
    server.reply("/catalog-v1.json", Reply::ok(envelope.to_bytes()));
    server.reply(
        &format!(
            "/releases/download/{}-{}/{}",
            descriptor.name, descriptor.version, descriptor.file
        ),
        Reply::ok(fs::read(archive).unwrap()),
    );

    let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
    let transport = HttpTransport::new(&policy);
    let catalog = refresh(
        &paths,
        &trust,
        &transport,
        &server.url("/catalog-v1.json"),
        now,
    )
    .unwrap();
    let dir = paths.runtime_dir(&descriptor.name, &descriptor.version);
    let started = Instant::now();
    let outcome = install(
        &paths,
        &catalog,
        &transport,
        &descriptor.name,
        &descriptor.version,
        now,
    )
    .unwrap();
    let took = started.elapsed();
    assert_eq!(outcome, InstallOutcome::Installed(dir.clone()));
    (dir, took)
}

/// The isolated profile under `root` that [`install_packed`] installs into.
fn profile(root: &Path) -> Paths {
    Paths {
        home: root.to_path_buf(),
        data: root.join("data"),
        profile: Profile::Isolated,
    }
}

fn required_path(name: &str) -> PathBuf {
    env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("set {name}; this test runs in CI after the PHP build"))
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// A new private folder under the system temp folder, removed on drop. A
/// copy of the one in `catalog_install.rs`, with a label so T4 can put a
/// space in the path.
struct TempRoot(PathBuf);

impl TempRoot {
    fn create(label: &str) -> Self {
        // The time and an in-process counter keep a folder left by an
        // earlier run of the same pid from being reused, and two tests
        // starting at once from sharing a name: creating it fails instead.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("{label}-{}-{nanos}-{index}", process::id()));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
