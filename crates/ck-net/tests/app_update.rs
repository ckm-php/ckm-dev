//! The app update without root: refresh, download and tamper check over loopback, then the root
//! side with a fake apt and dpkg. Debug Linux only; nothing is installed.
#![cfg(all(debug_assertions, target_os = "linux"))]

#[path = "support/server.rs"]
mod server;
#[path = "../../ck-core/tests/support/signing.rs"]
mod signing;

use std::cell::RefCell;
use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ck_core::Error;
use ck_core::app_update::{self, APT_GET, DEB, DPKG_QUERY, Installed, Ran};
use ck_core::catalog::refresh;
use ck_core::catalog::schema::Platform;
use ck_core::catalog::trust::{SIGNING_CONTEXT, Trust};
use ck_core::download::policy::TransportPolicy;
use ck_core::layout;
use ck_core::paths::{Paths, Profile};
use ck_net::HttpTransport;
use serde_json::{Value, json};

use server::{Reply, TestServer};
use signing::TestKey;

const NOW: u64 = 1_800_000_000;
const EXPIRES: u64 = NOW + 90 * 24 * 60 * 60;

const CURRENT: &str = "1.0.0";
const OFFERED: &str = "9.0.0";

const PACKAGE_TARGET: &str = "/ck-dev_9.0.0_amd64.deb";

#[test]
fn a_pinned_package_downloads_privately_a_tampered_one_is_deleted_and_root_installs_only_its_copy()
{
    let root = TempRoot::create();
    let paths = Paths {
        home: root.path().to_path_buf(),
        data: root.path().join("data"),
        profile: Profile::Isolated,
    };
    layout::ensure(&paths).unwrap();

    let server = TestServer::start();
    let package_bytes = package_bytes();
    let platform = Platform::current().expect("a v1 computer");
    let mut payload: Value =
        serde_json::from_slice(&signing::payload(7, EXPIRES, json!([]))).unwrap();
    payload["app"] = json!({
        "version": OFFERED,
        "notes": "Updates from inside the app.",
        "artifacts": [{
            "os": platform.os.as_str(),
            "arch": platform.arch.as_str(),
            "url": server.url(PACKAGE_TARGET),
            "sha256": signing::sha256_hex(&package_bytes),
            "size": package_bytes.len(),
            "kind": DEB,
        }],
    });
    let key = TestKey::generate();
    let envelope = key
        .sign(SIGNING_CONTEXT, &serde_json::to_vec(&payload).unwrap())
        .to_bytes();
    server.reply("/catalog-v1.json", Reply::ok(envelope));

    let trust = Trust::new(vec![key.verifying_key()], 0).unwrap();
    let transport = HttpTransport::new(&TransportPolicy::current(paths.profile));
    let now = UNIX_EPOCH + Duration::from_secs(NOW);
    let catalog = refresh(
        &paths,
        &trust,
        &transport,
        &server.url("/catalog-v1.json"),
        now,
    )
    .unwrap();

    // Deleted, nothing kept.
    let mut tampered = package_bytes.clone();
    tampered[package_bytes.len() / 2] ^= 1;
    server.reply(PACKAGE_TARGET, Reply::ok(tampered));
    let error = app_update::download(&paths, &transport, &catalog, CURRENT, now).unwrap_err();
    assert!(matches!(error, Error::ChecksumMismatch { .. }), "{error:?}");
    assert_eq!(entries(&paths.downloads_dir()), Vec::<PathBuf>::new());

    server.reply(PACKAGE_TARGET, Reply::ok(package_bytes.clone()));
    let package = app_update::download(&paths, &transport, &catalog, CURRENT, now).unwrap();
    assert_eq!(package.version(), OFFERED);
    assert_eq!(
        package.path().parent(),
        Some(paths.downloads_dir().as_path())
    );
    assert_eq!(fs::read(package.path()).unwrap(), package_bytes);
    assert_eq!(mode(package.path()), 0o600);
    assert_eq!(mode(&paths.downloads_dir()), 0o700);

    // Only root's copy reaches apt.
    let plan = app_update::plan_install(
        &fs::read(paths.catalog_file()).unwrap(),
        &trust,
        CURRENT,
        Some(platform),
        now,
    )
    .unwrap();
    let run = root.path().join("run");
    DirBuilder::new().mode(0o700).create(&run).unwrap();
    let staged = app_update::stage(&plan, package.path(), &run).unwrap();
    let copy = staged.deb().to_path_buf();

    let calls = RefCell::new(Vec::new());
    let runner = |program: &str, args: &[OsString]| -> ck_core::Result<Ran> {
        let seen = (program == APT_GET).then(|| fs::read(args.last().unwrap()).unwrap());
        calls
            .borrow_mut()
            .push((program.to_owned(), args.to_vec(), seen));
        let stdout = if program == DPKG_QUERY {
            format!("install ok installed\t{OFFERED}\n").into_bytes()
        } else {
            Vec::new()
        };
        Ok(Ran {
            success: true,
            code: Some(0),
            stdout,
            stderr: Vec::new(),
        })
    };
    let installed = app_update::install_with(staged, &plan, &runner).unwrap();
    assert_eq!(
        installed,
        Installed {
            from: CURRENT.to_owned(),
            version: OFFERED.to_owned(),
        }
    );
    let calls = calls.into_inner();
    let programs: Vec<&str> = calls.iter().map(|(program, ..)| program.as_str()).collect();
    assert_eq!(programs, [APT_GET, DPKG_QUERY]);
    assert_eq!(calls[0].1, app_update::apt_arguments(&copy));
    assert!(copy.starts_with(&run), "{}", copy.display());
    assert_eq!(calls[0].2.as_deref(), Some(package_bytes.as_slice()));
    // The user's download stays until dropped.
    assert_eq!(entries(&run), Vec::<PathBuf>::new());
    assert!(package.path().exists());
    drop(package);
    assert_eq!(entries(&paths.downloads_dir()), Vec::<PathBuf>::new());

    assert_eq!(
        server.request_lines(),
        [
            "GET /catalog-v1.json HTTP/1.1",
            "GET /ck-dev_9.0.0_amd64.deb HTTP/1.1",
            "GET /ck-dev_9.0.0_amd64.deb HTTP/1.1",
        ]
    );
}

fn package_bytes() -> Vec<u8> {
    (0..3 * 64 * 1024 + 77).map(|i| (i % 251) as u8).collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn create() -> Self {
        // Keeps a leftover folder from being reused.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "ck-net-app-update-{}-{nanos}-{index}",
            process::id()
        ));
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
