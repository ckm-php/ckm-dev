//! Round 23's TLS contract, end to end and self-contained: a real Nginx
//! from a built candidate archive serves a site's HTTPS block with the
//! certificate the profile's local CA issued, and a client whose root
//! store holds that CA and nothing else completes the handshake — the
//! handshake itself is the proof of the chain.
//!
//! `#[ignore]`: it needs a built Nginx archive. Set:
//!
//! - `CK_NGINX_ARCHIVE`: the built `tar.gz`, whose file name carries the
//!   version (`nginx-<version>-<os>-<cpu>.tar.gz`).
//! - `CK_SITES_TLS_EXPECT` (optional): the HTTP status to demand. The
//!   default site runs on a PHP line that is not installed, so the
//!   expected answer is `503` — the stub over TLS; a run with PHP
//!   installed and a real page can demand `200`.
//!
//! Everything happens in a temporary data folder, removed on drop: never
//! the real one, never the real hosts file, no elevation.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, Stream};
use tar::Archive;

use ck_certs::RcgenProvider;
use ck_core::catalog::schema::{RuntimeName, RuntimeVersion};
use ck_core::certs::CertProvider;
use ck_core::layout;
use ck_core::paths::{Paths, Profile};
use ck_core::service::spec::ServiceId;
use ck_core::site::{self, Site};
use ck_core::{config, install};

const DOMAIN: &str = "alpha.test";

#[test]
#[ignore = "requires a built Nginx archive; set CK_NGINX_ARCHIVE"]
fn nginx_serves_a_sites_https_block_under_its_own_ca() {
    let archive =
        PathBuf::from(std::env::var_os("CK_NGINX_ARCHIVE").expect("set CK_NGINX_ARCHIVE"));
    let expected = std::env::var("CK_SITES_TLS_EXPECT").unwrap_or_else(|_| "503".to_owned());
    let version = version_from_archive(&archive);

    // A throwaway profile, built the way the supervisor's start builds it.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("ck-sites-tls-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let data = home.join("ck-dev");
    let paths = Paths {
        home: home.clone(),
        data: data.clone(),
        profile: Profile::Standard,
    };
    layout::ensure(&paths).unwrap();

    // The runtime, extracted exactly as the installer unpacks it.
    let root = paths.runtime_dir(
        &RuntimeName::new("nginx").unwrap(),
        &RuntimeVersion::new(version.clone()).unwrap(),
    );
    std::fs::create_dir_all(&root).unwrap();
    unpack(&archive, &root);

    // The site: a real root with a page, on a line nothing installed
    // serves, so the HTTPS answer is the 503 stub (or a real page in a
    // PHP-bearing run, when `CK_SITES_TLS_EXPECT` says so).
    let site_root = home.join("web");
    std::fs::create_dir_all(&site_root).unwrap();
    std::fs::write(site_root.join("index.php"), b"<?php echo 'alpha over TLS';").unwrap();
    let sites = vec![Site {
        slug: "alpha".to_owned(),
        root: site_root,
        php_line: "8.5".to_owned(),
        rewrite: site::Rewrite::FrontController,
        web_dir: String::new(),
        https: true,
        node: None,
        startup: None,
    }];
    site::save(&paths, &sites).unwrap();

    // The CA and the site's certificate, then the config that names them.
    RcgenProvider.ensure_certs(&paths, &sites).unwrap();
    let installed = install::installed(&paths).unwrap();
    config::generate(&paths, &installed, &sites).unwrap();
    let conf = config::nginx_conf_path(&paths);

    // Nginx, started exactly as the adapter starts it — after the HTTPS
    // port moves to a free reserved one, so this test never touches the
    // port a real CK Dev could be serving.
    let contents = std::fs::read_to_string(&conf).unwrap();
    let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let tls_port = reserve.local_addr().unwrap().port();
    // 8443 is D15's HTTPS port; the generated line names it.
    let pinned = "listen 127.0.0.1:8443 ssl;";
    assert!(contents.contains(pinned));
    // The plain web port moves too: a CK Dev running on this machine holds
    // 8900, and nginx refuses to start when any one listen fails.
    let web = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let web_port = web.local_addr().unwrap().port();
    drop(web);
    let web_pinned = format!("listen 127.0.0.1:{};", ck_core::ports::WEB);
    assert!(contents.contains(&web_pinned));
    // Prefixes, so the default servers' lines move with the sites'.
    let rendered = contents
        .replace(
            "listen 127.0.0.1:8443 ",
            &format!("listen 127.0.0.1:{tls_port} "),
        )
        .replace(
            &format!("listen 127.0.0.1:{} ", ck_core::ports::WEB),
            &format!("listen 127.0.0.1:{web_port} "),
        )
        .replace(&web_pinned, &format!("listen 127.0.0.1:{web_port};"));
    layout::write_atomic(&conf, rendered.as_bytes()).unwrap();
    // Nginx needs the port, so the reservation ends here.
    drop(reserve);

    let bin = root.join("bin").join("nginx");
    let log = paths.service_log(&ServiceId::new("nginx").unwrap());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let child = Command::new(&bin)
        .arg("-p")
        .arg(&data)
        .arg("-c")
        .arg(&conf)
        .arg("-g")
        .arg("daemon off;")
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .expect("nginx starts");
    // A panic anywhere below still stops nginx and removes the profile:
    // the guard owns the child and the folder, and drops cleanly.
    let guard = Cleanup {
        home: home.clone(),
        child,
    };

    // Readiness: the reserved TLS port answers.
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, tls_port));
    let ready = wait_for(address, Duration::from_secs(10));
    let fetched = ready.then(|| fetch(&paths, tls_port));

    // However the fetch went, nginx stops gracefully, like the manager
    // stops it: the pid file it wrote makes `-s quit` work. The guard's
    // drop then reaps the child and removes the profile.
    let _ = Command::new(&bin)
        .arg("-p")
        .arg(&data)
        .arg("-c")
        .arg(&conf)
        .arg("-s")
        .arg("quit")
        .status();
    // The conf goes back to its generated bytes before the profile goes:
    // nothing of this test's port rewrite survives the run either way.
    layout::write_atomic(&conf, contents.as_bytes()).unwrap();
    drop(guard);

    let response = match fetched {
        Some(response) => response,
        None => panic!(
            "nginx never answered on {tls_port}; its log:\n{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        ),
    };
    let status = response
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    assert_eq!(status, expected, "{response}");

    // The guard has already stopped the child and removed the profile.
}

/// The one root this client trusts: the profile's own CA. A completed
/// handshake proves the site's certificate chains to it and to nothing
/// else the system trusts.
fn fetch(paths: &Paths, port: u16) -> String {
    let pem = std::fs::read_to_string(paths.ca_cert_file()).unwrap();
    let der = pem_to_der(&pem);
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(der)).expect("the CA parses");
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(DOMAIN.to_owned()).expect("the domain is a valid name");
    let mut tcp = TcpStream::connect(("127.0.0.1", port)).expect("nginx answers on its port");
    let mut conn = ClientConnection::new(std::sync::Arc::new(config), name).unwrap();
    let mut tls = Stream::new(&mut conn, &mut tcp);
    use std::io::Write as _;
    tls.write_all(
        format!("GET / HTTP/1.1\r\nHost: {DOMAIN}\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .unwrap();
    let mut response = String::new();
    tls.read_to_string(&mut response).unwrap();
    response
}

/// `nginx-1.30.8-ck2-linux-x86_64.tar.gz` → `1.30.8-ck2`: the version is
/// everything before the archive's last two dash-separated tokens, the OS
/// and the CPU.
fn version_from_archive(archive: &Path) -> String {
    let name = archive
        .file_name()
        .expect("the archive has a file name")
        .to_str()
        .expect("the archive name is UTF-8");
    let name = name
        .strip_suffix(".tar.gz")
        .unwrap_or_else(|| panic!("the archive is not a tar.gz: {name}"));
    let rest = name
        .strip_prefix("nginx-")
        .unwrap_or_else(|| panic!("cannot read a version from {name}"));
    let mut parts = rest.rsplitn(3, '-');
    let _cpu = parts.next().expect("a CPU");
    let _os = parts.next().expect("an OS");
    parts.next().expect("a version").to_owned()
}

/// Unpacks the candidate archive into the version folder, as the
/// installer's extractor does: one archive, one destination.
fn unpack(archive: &Path, destination: &Path) {
    let file = std::fs::File::open(archive).unwrap();
    let mut tar = Archive::new(GzDecoder::new(file));
    tar.unpack(destination).unwrap();
}

fn wait_for(address: SocketAddr, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if TcpListener::bind(address).is_err() {
            // Something already listens there: nginx is up.
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Stops nginx and removes the profile when dropped, so a panic inside
/// the test leaks neither the process nor the folder. The normal path
/// stops nginx gracefully first; this guard's kill is the fallback.
struct Cleanup {
    home: PathBuf,
    child: std::process::Child,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// The DER bytes between one PEM certificate's markers.
fn pem_to_der(pem: &str) -> Vec<u8> {
    let mut base64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        if line.starts_with("-----BEGIN") {
            inside = true;
            continue;
        }
        if line.starts_with("-----END") {
            break;
        }
        if inside {
            base64.push_str(line.trim());
        }
    }
    STANDARD
        .decode(base64.as_bytes())
        .expect("the certificate's body is base64")
}
