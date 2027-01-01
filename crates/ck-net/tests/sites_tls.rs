//! A real Nginx serves a site over HTTPS with the profile CA's certificate, and a client trusting
//! only that CA completes the handshake. `#[ignore]`; needs `CK_NGINX_ARCHIVE`, optionally
//! `CK_SITES_TLS_EXPECT`. Temporary folder only.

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

    let root = paths.runtime_dir(
        &RuntimeName::new("nginx").unwrap(),
        &RuntimeVersion::new(version.clone()).unwrap(),
    );
    std::fs::create_dir_all(&root).unwrap();
    unpack(&archive, &root);

    // A line nothing installed serves, so HTTPS answers the 503 stub.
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

    RcgenProvider.ensure_certs(&paths, &sites).unwrap();
    let installed = install::installed(&paths).unwrap();
    config::generate(&paths, &installed, &sites).unwrap();
    let conf = config::nginx_conf_path(&paths);

    // Start as the adapter does, on a free HTTPS port.
    let contents = std::fs::read_to_string(&conf).unwrap();
    let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let tls_port = reserve.local_addr().unwrap().port();
    // D15's HTTPS port.
    let pinned = "listen 127.0.0.1:8443 ssl;";
    assert!(contents.contains(pinned));
    // The web port moves too: nginx fails if any listen does.
    let web = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let web_port = web.local_addr().unwrap().port();
    drop(web);
    let web_pinned = format!("listen 127.0.0.1:{};", ck_core::ports::WEB);
    assert!(contents.contains(&web_pinned));
    // Prefixes, so the default servers' lines move too.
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
    // The guard stops nginx and removes the profile even on panic.
    let guard = Cleanup {
        home: home.clone(),
        child,
    };

    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, tls_port));
    let ready = wait_for(address, Duration::from_secs(10));
    let fetched = ready.then(|| fetch(&paths, tls_port));

    // Graceful stop, as the manager does.
    let _ = Command::new(&bin)
        .arg("-p")
        .arg(&data)
        .arg("-c")
        .arg(&conf)
        .arg("-s")
        .arg("quit")
        .status();
    // Restore the generated bytes.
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
}

/// The only trusted root, so the handshake proves the chain.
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

/// The version is everything before the OS and CPU tokens.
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

fn unpack(archive: &Path, destination: &Path) {
    let file = std::fs::File::open(archive).unwrap();
    let mut tar = Archive::new(GzDecoder::new(file));
    tar.unpack(destination).unwrap();
}

fn wait_for(address: SocketAddr, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if TcpListener::bind(address).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Kill is only the fallback.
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
