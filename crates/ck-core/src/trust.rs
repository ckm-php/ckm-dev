//! The trust stores (round 23, D30): the local CA installed on an explicit
//! sync, never at service start, into every store a browser on Linux reads.
//!
//! The contract every future round keeps:
//!
//! - The CA is installed only as `ck-dev-ca.crt` in the system's local
//!   folder, only by the `trust-apply` helper flag, and only after the
//!   caller proved the file carries our `.test`-only CA profile
//!   (`ck_certs::validate_ca_profile`): a local user cannot make root
//!   trust an arbitrary certificate, because the profile a planted file
//!   must match can only ever speak for `.test`.
//! - The same one click also imports the CA into the NSS user database
//!   (`~/.pki/nssdb`, what Chromium-family browsers read) and into every
//!   Firefox profile, both as the user and both without elevation — the
//!   system store alone leaves Chrome, Brave and Edge warning, which is
//!   not a trust flow a user should have to finish by hand.
//! - Removal is the user's: `ck trust remove` takes the CA out of all
//!   three stores and refreshes the system bundle.

use std::{fs, io, path::Path, path::PathBuf, process::Command};

use crate::error::{Error, Result};
use crate::paths::Paths;

/// The one file name CK Dev owns in the system's local certificate folder.
pub const INSTALLED_NAME: &str = "ck-dev-ca.crt";

/// The nickname the CA carries in the NSS databases — the same name as
/// `ck-certs`' common name, spelled here because `ck-core` cannot depend
/// on `ck-certs`.
pub const CA_NICKNAME: &str = "CK Dev Local CA";

/// Debian and Ubuntu's local certificate folder, merged into the system
/// bundle by `update-ca-certificates`.
#[cfg(target_os = "linux")]
pub const SYSTEM_CA_DIR: &str = "/usr/local/share/ca-certificates";

/// Where the installed CA lives.
#[cfg(target_os = "linux")]
pub fn installed_path() -> PathBuf {
    Path::new(SYSTEM_CA_DIR).join(INSTALLED_NAME)
}

/// What a sync would find, for `ck trust status` and the app's notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    /// The installed CA is byte-for-byte the profile's own.
    Current,
    /// A file is installed but it is not this profile's CA (another
    /// profile's, or a stale one).
    NeedsSync,
    /// Nothing is installed under our name.
    NotInstalled,
}

/// Whether the system store holds exactly this profile's CA. Reading the
/// installed file needs no elevation: the folder is world-readable.
#[cfg(target_os = "linux")]
pub fn status(paths: &Paths) -> TrustStatus {
    let Ok(installed) = fs::read(installed_path()) else {
        return TrustStatus::NotInstalled;
    };
    match fs::read(paths.ca_cert_file()) {
        Ok(ours) if ours == installed => TrustStatus::Current,
        _ => TrustStatus::NeedsSync,
    }
}

/// Copies already-validated CA bytes into the system's local folder and
/// refreshes the bundle. Runs as root, from the `trust-apply` helper. The
/// bytes are the ones the caller read once and proved against the
/// `.test`-only profile — this never re-opens any path, so nothing can
/// change under the source between the check and the write, and a local
/// user cannot make root trust anything wider.
#[cfg(target_os = "linux")]
pub fn install(bytes: &[u8]) -> Result<()> {
    let installed = installed_path();
    let dir = installed
        .parent()
        .ok_or_else(|| Error::Internal(format!("{} has no parent folder", installed.display())))?;
    // Same folder, same name, hidden temporary: the bundle never sees a
    // half-written certificate, and the rename is atomic.
    let tmp = dir.join(format!(".{INSTALLED_NAME}.ck-new"));
    fs::write(&tmp, bytes).map_err(|e| Error::io("write", &tmp, e))?;
    fs::rename(&tmp, &installed).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::io("install", &installed, e)
    })?;
    refresh_bundle()
}

/// Where `update-ca-certificates` keeps the per-certificate links it makes.
#[cfg(target_os = "linux")]
pub const SYSTEM_LINKS_DIR: &str = "/etc/ssl/certs";

/// Removes the links `update-ca-certificates` made for our file: the name
/// link and the hash link `openssl rehash` derived from it. The bundle
/// refresh does not clean them — it only looks at the folder it reads, and
/// our file is already gone, so its own change counter stays at zero — and
/// they would otherwise dangle in `/etc/ssl/certs` forever. Only symlinks
/// whose target is exactly our installed path are touched.
#[cfg(target_os = "linux")]
fn remove_links(dir: &Path, installed: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("list", dir, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let path = entry.path();
        // A folder holds files too; only links are ours to remove.
        let Ok(target) = fs::read_link(&path) else {
            continue;
        };
        let target = if target.is_absolute() {
            target
        } else {
            dir.join(target)
        };
        if target == installed {
            fs::remove_file(&path).map_err(|e| Error::io("remove", &path, e))?;
        }
    }
    Ok(())
}

/// Removes the installed CA, its links and refreshes the bundle. Runs as
/// root, from the `trust-remove` helper. The file goes by name: a foreign
/// file at CK Dev's reserved name is exactly the thing worth removing.
#[cfg(target_os = "linux")]
pub fn remove() -> Result<()> {
    let installed = installed_path();
    let links = remove_links(Path::new(SYSTEM_LINKS_DIR), &installed);
    match fs::remove_file(&installed) {
        Ok(()) => {
            links?;
            refresh_bundle()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A stale removal: the links of an earlier run are still ours.
            links
        }
        Err(e) => Err(Error::io("remove", &installed, e)),
    }
}

/// Merges the local folder into the system bundle. `update-ca-certificates`
/// is Debian and Ubuntu's tool, and it lives in `/usr/sbin` — a stripped
/// root environment (pkexec) has no `/usr/sbin` on PATH, so the absolute
/// paths come first and the bare name is only the last resort for a dev
/// machine where the tool may sit elsewhere.
#[cfg(target_os = "linux")]
fn refresh_bundle() -> Result<()> {
    let tools = [
        "/usr/sbin/update-ca-certificates",
        "/sbin/update-ca-certificates",
        "update-ca-certificates",
    ];
    for tool in tools {
        match Command::new(tool).status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                return Err(Error::Internal(format!(
                    "update-ca-certificates did not finish (exit {}); \
                     run it by hand to complete the change",
                    status.code().unwrap_or(-1),
                )));
            }
            // The next known location is tried before giving up.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::os("run update-ca-certificates", e)),
        }
    }
    Err(Error::Internal(
        "update-ca-certificates cannot be found (looked in /usr/sbin, /sbin and PATH); \
         this round supports Debian and Ubuntu (D26)"
            .to_owned(),
    ))
}

/// A `certutil` command against one NSS database. `certutil` is
/// `libnss3-tools`, which the deb depends on; a bare dev machine may not
/// have it, and every caller answers `Ok(false)`/`Ok(0)` for that case
/// rather than failing a sync whose system-store half worked.
#[cfg(target_os = "linux")]
fn certutil(db: &Path) -> Command {
    let mut command = Command::new("certutil");
    command.arg("-d").arg(format!("sql:{}", db.display()));
    command
}

/// Runs a `certutil` command, answering `None` when the tool is not
/// installed at all.
#[cfg(target_os = "linux")]
fn run_certutil(command: &mut Command) -> Result<Option<std::process::ExitStatus>> {
    match command.status() {
        Ok(status) => Ok(Some(status)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::os("run certutil", e)),
    }
}

/// Creates `~/.pki/nssdb` with an empty database when it does not exist
/// yet: `certutil -A` will not create one itself, and Chromium-family
/// browsers read exactly this folder.
#[cfg(target_os = "linux")]
fn ensure_nss_db(db: &Path) -> Result<()> {
    if db.join("cert9.db").exists() {
        return Ok(());
    }
    fs::create_dir_all(db).map_err(|e| Error::io("create", db, e))?;
    let mut command = certutil(db);
    command.args(["-N", "--empty-password"]);
    match run_certutil(&mut command)? {
        Some(status) if status.success() => Ok(()),
        Some(status) => Err(Error::Internal(format!(
            "certutil could not create the NSS database in {} (exit {})",
            db.display(),
            status.code().unwrap_or(-1),
        ))),
        // No certutil: the import that follows reports it as skipped.
        None => Ok(()),
    }
}

/// Imports the CA into the NSS user database (`~/.pki/nssdb`), the store
/// Chromium-family browsers on Linux read for locally managed roots —
/// Brave, Chrome and Edge included. Runs as the user: no elevation.
///
/// `Ok(false)` when `certutil` is not installed: the deb carries
/// `libnss3-tools`, so an installed app always has it, but a bare dev
/// machine may not, and the system store still installed successfully.
#[cfg(target_os = "linux")]
pub fn install_nss(home: &Path, ca: &Path) -> Result<bool> {
    let db = home.join(".pki").join("nssdb");
    ensure_nss_db(&db)?;
    let mut command = certutil(&db);
    command
        .args(["-A", "-t", "C,,", "-n", CA_NICKNAME, "-i"])
        .arg(ca);
    let Some(status) = run_certutil(&mut command)? else {
        return Ok(false);
    };
    if !status.success() {
        return Err(Error::Internal(format!(
            "certutil did not import the CA into the NSS database (exit {}); \
             a browser holding the database open must be closed first",
            status.code().unwrap_or(-1),
        )));
    }
    Ok(true)
}

/// Removes the CA from the NSS user database. Same shape as
/// [`install_nss`]: the user's own database, `Ok(false)` when the tool or
/// the database is missing.
#[cfg(target_os = "linux")]
pub fn remove_nss(home: &Path) -> Result<bool> {
    let db = home.join(".pki").join("nssdb");
    if !db.join("cert9.db").exists() {
        return Ok(false);
    }
    let mut command = certutil(&db);
    command.args(["-D", "-n", CA_NICKNAME]);
    let Some(status) = run_certutil(&mut command)? else {
        return Ok(false);
    };
    Ok(status.success())
}

/// The Firefox profiles under `home` that hold a `cert9.db`.
#[cfg(target_os = "linux")]
fn firefox_profiles(home: &Path) -> Result<Vec<PathBuf>> {
    let profiles = home.join(".mozilla").join("firefox");
    let entries = match fs::read_dir(&profiles) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("list", &profiles, e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", &profiles, e))?;
        let profile = entry.path();
        if profile.join("cert9.db").exists() {
            found.push(profile);
        }
    }
    Ok(found)
}

/// Imports the CA into every Firefox profile under `home` that holds a
/// `cert9.db`. Firefox keeps its own store; this is the same best-effort
/// `mkcert` makes, and a running Firefox locks its database, so a locked
/// profile is skipped, not failed.
///
/// Returns the number of profiles imported into.
#[cfg(target_os = "linux")]
pub fn import_firefox(home: &Path, ca: &Path) -> Result<usize> {
    let mut imported = 0;
    for profile in firefox_profiles(home)? {
        let mut command = certutil(&profile);
        command
            .args(["-A", "-t", "CT,C,C", "-n", CA_NICKNAME, "-i"])
            .arg(ca);
        match run_certutil(&mut command)? {
            Some(status) if status.success() => imported += 1,
            Some(_) => continue,
            None => return Ok(imported),
        }
    }
    Ok(imported)
}

/// Removes the CA from every Firefox profile, the mirror of
/// [`import_firefox`].
#[cfg(target_os = "linux")]
pub fn remove_firefox(home: &Path) -> Result<usize> {
    let mut removed = 0;
    for profile in firefox_profiles(home)? {
        let mut command = certutil(&profile);
        command.args(["-D", "-n", CA_NICKNAME]);
        match run_certutil(&mut command)? {
            Some(status) if status.success() => removed += 1,
            Some(_) => continue,
            None => return Ok(removed),
        }
    }
    Ok(removed)
}

/// The user-level halves of a trust sync, before the elevated system-store
/// step: the NSS database (Chromium-family browsers) and every Firefox
/// profile. Returns whether the NSS half ran and how many Firefox
/// profiles were imported into.
#[cfg(target_os = "linux")]
pub fn sync_user_stores(home: &Path, ca: &Path) -> Result<(bool, usize)> {
    let nss = install_nss(home, ca)?;
    let firefox = import_firefox(home, ca)?;
    Ok((nss, firefox))
}

/// The user-level halves of a trust removal.
#[cfg(target_os = "linux")]
pub fn remove_user_stores(home: &Path) -> Result<(bool, usize)> {
    let nss = remove_nss(home)?;
    let firefox = remove_firefox(home)?;
    Ok((nss, firefox))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use crate::test_support::TempDir;

    /// A throwaway CA with the profile's name: `certutil` stores the bytes
    /// without validating them, so nothing here needs to chain to anything.
    const FIXTURE_CA: &str = "-----BEGIN CERTIFICATE-----
MIIC4zCCAcugAwIBAgIUVvvtZLWORFXifZETxkZEAD9ER6owDQYJKoZIhvcNAQEL
BQAwGjEYMBYGA1UEAwwPQ0sgRGV2IExvY2FsIENBMB4XDTI2MTIwNzE3NTg0N1oX
DTM2MTIwNDE3NTg0N1owGjEYMBYGA1UEAwwPQ0sgRGV2IExvY2FsIENBMIIBIjAN
BgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAx1BBGkB265TuVy0eMnhBRob/OkL+
13TZt/zDbSXho9zeyNVxJmCktI3aqav03A6JEU93KS17g8EjtV/YAbjsvuQKKf8n
CsmTyd1dRie4PynQ7Hwm2VEiUg/o39wyS6+BGM0BXBbXTVUrWvuMM11iE3wC3WUj
0mMjTuDCb6PkH8VRUR0preynCiNI9nlzaxdthqrl+yYmxMQ0rr3iBwjBxnMJu0cK
qtxx+nh0hiQ0Fg+I5nC/9PQHdIxkGw3VXMKMcfCPUIXrMaHyC01dHaogfBiKtLxL
82bDVkBIj8Q+SZJvZXVnS+xWPLMRbCV67ZBZbIRL1piAmSeCSPecwJ5WRQIDAQAB
oyEwHzAdBgNVHQ4EFgQUkaM979ufLdf1/Kmjs0W08cpi5GMwDQYJKoZIhvcNAQEL
BQADggEBAIvuAWXSiXQQknQXAfGwyMn8/kWyHugQSGR7MtQ3GNm3uL43/7Uxcpfj
N7Qavdv1ROd4glhbs5sBhvGRku2Xktcr82FuqDtsUuwloBYvSYV3MgrB3fNNy61w
NYCJYm6QYBK0o9kRP9UsXUkhBmNAX/KVm6U2m/dp4jxdb58H2apk2spHnGCEnDu4
MUb26ZBUwqDqHkRVqQhs/NrVlamXIpWuq2ZSxzQroD0LNrgWw15NJfFgs14yi9pk
cmZeC41QFxSFba4ai7McooPyl/EQtKn9V9VNXsgQEGtTTBvlSrNsgruUyDg5vHsv
tdf5OOn/20zblXqJhPeT2oSCIk+Q+u4=
-----END CERTIFICATE-----
";

    /// `certutil` is `libnss3-tools`: present on an installed app (the deb
    /// depends on it), absent on some bare dev machines. The tests skip
    /// there rather than fail a machine for a missing optional tool.
    fn certutil() -> bool {
        Command::new("certutil")
            .arg("-H")
            .output()
            .map(|_| true)
            .unwrap_or(false)
    }

    /// The CA written to a file the imports can read.
    fn fixture_ca(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("ca.crt");
        std::fs::write(&path, FIXTURE_CA).unwrap();
        path
    }

    /// Whether one NSS database lists the CA's nickname.
    fn listed(db: &Path) -> bool {
        let output = Command::new("certutil")
            .arg("-L")
            .arg("-d")
            .arg(format!("sql:{}", db.display()))
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(super::CA_NICKNAME)
    }

    #[test]
    fn the_nss_database_is_created_imported_and_cleared() {
        if !certutil() {
            return;
        }
        let home = TempDir::new("trust-nss");
        let ca = fixture_ca(home.path());
        let db = home.path().join(".pki").join("nssdb");
        assert!(!db.exists(), "the fixture starts without a database");

        assert!(super::install_nss(home.path(), &ca).unwrap());
        assert!(db.join("cert9.db").exists(), "the database was created");
        assert!(listed(&db), "the CA is in the database");

        // A second import is the same state, not an error.
        assert!(super::install_nss(home.path(), &ca).unwrap());

        assert!(super::remove_nss(home.path()).unwrap());
        assert!(!listed(&db), "the CA is out of the database");
    }

    #[test]
    fn every_firefox_profile_with_a_database_is_imported() {
        if !certutil() {
            return;
        }
        let home = TempDir::new("trust-firefox");
        let ca = fixture_ca(home.path());
        let firefox = home.path().join(".mozilla").join("firefox");
        let first = firefox.join("aaaa.default");
        let second = firefox.join("bbbb.default-release");
        let empty = firefox.join("cccc.never-started");
        for profile in [&first, &second] {
            std::fs::create_dir_all(profile).unwrap();
            let status = Command::new("certutil")
                .arg("-N")
                .arg("--empty-password")
                .arg("-d")
                .arg(format!("sql:{}", profile.display()))
                .status()
                .unwrap();
            assert!(status.success(), "the fixture database was created");
        }
        std::fs::create_dir_all(&empty).unwrap();

        assert_eq!(super::import_firefox(home.path(), &ca).unwrap(), 2);
        assert!(listed(&first));
        assert!(listed(&second));
        assert!(!listed(&empty), "a folder without cert9.db is left alone");

        assert_eq!(super::remove_firefox(home.path()).unwrap(), 2);
        assert!(!listed(&first));
        assert!(!listed(&second));
    }

    #[test]
    fn a_machine_without_firefox_is_not_an_error() {
        let home = TempDir::new("trust-no-firefox");
        let ca = fixture_ca(home.path());
        assert_eq!(super::import_firefox(home.path(), &ca).unwrap(), 0);
        assert_eq!(super::remove_firefox(home.path()).unwrap(), 0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod link_tests {
    use std::os::unix::fs::symlink;

    use crate::test_support::TempDir;

    #[test]
    fn only_the_links_to_our_file_are_removed() {
        let dir = TempDir::new("trust-links");
        let installed = dir.path().join("ck-dev-ca.crt");
        std::fs::write(&installed, "the CA").unwrap();
        let name_link = dir.path().join("ck-dev-ca.pem");
        let hash_link = dir.path().join("79d0e99f.0");
        let foreign = dir.path().join("other-ca.pem");
        symlink(&installed, &name_link).unwrap();
        symlink(&installed, &hash_link).unwrap();
        symlink(dir.path().join("foreign.crt"), &foreign).unwrap();
        let bundle = dir.path().join("ca-certificates.crt");
        std::fs::write(&bundle, "bundle").unwrap();

        super::remove_links(dir.path(), &installed).unwrap();

        assert!(
            std::fs::symlink_metadata(&name_link).is_err(),
            "the name link is gone"
        );
        assert!(
            std::fs::symlink_metadata(&hash_link).is_err(),
            "the hash link is gone"
        );
        assert!(
            std::fs::symlink_metadata(&foreign).is_ok(),
            "a foreign link stays"
        );
        assert!(
            installed.exists(),
            "the installed file itself is not touched"
        );
        assert!(bundle.exists(), "a regular file in the folder stays");
    }
}
