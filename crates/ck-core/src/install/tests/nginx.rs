use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::*;
use crate::catalog::schema::Sha256Digest;
use crate::config;
use crate::ports;
use crate::runtime;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::supervisor::registry;

const DENIED_SOURCE: [(&str, &str); 7] = [
    ("test.phtml", "404"),
    ("test.php.bak", "404"),
    ("test.php.html", "404"),
    ("test.php~", "404"),
    ("test.phar", "404"),
    ("test.phar.html", "404"),
    ("Config.Inc.Php", "403"),
];

#[test]
fn nginx_stages_switches_and_removes_versions_independently() {
    let _spawns = test_support::spawn_guard();
    let old = "1.30.8-ck1";
    let new = "1.31.0-ck1";
    let setup = Setup::for_runtime("nginx", &[(old, archive(old)), (new, archive(new))]);
    let service = setup.runtime_service();
    let standard = Paths {
        profile: Profile::Standard,
        ..setup.paths.clone()
    };
    let verify_selection = |version: &str| {
        let name = RuntimeName::new("nginx").unwrap();
        let specs = registry::load(&standard).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].program,
            standard.runtime_dir(&name, &ver(version)).join("bin/nginx")
        );
        let selected: Vec<_> = runtime::installed_with_selection(&standard)
            .unwrap()
            .into_iter()
            .filter_map(|(runtime, selected)| selected.then_some(runtime.version))
            .collect();
        assert_eq!(selected, [ver(version)]);
    };

    service.install("nginx", old, || at(NOW)).unwrap();
    // One Nginx (round 25): a second version is updated to, not installed.
    let refused = service.install("nginx", new, || at(NOW)).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("nginx 1.30.8-ck1 is already installed; update it instead"),
        "{refused}"
    );
    verify_selection(old);

    service.update("nginx", new, || at(NOW)).unwrap();
    verify_selection(new);
    let requests = setup.requests();
    runtime::select(&setup.paths, "nginx", old).unwrap();
    verify_selection(old);
    runtime::uninstall(&setup.paths, "nginx", new).unwrap();
    verify_selection(old);
    runtime::uninstall(&setup.paths, "nginx", old).unwrap();
    assert!(registry::load(&standard).unwrap().is_empty());
    assert_eq!(setup.requests(), requests);
}

#[tokio::test]
#[ignore = "requires a locally built or CI-built Nginx candidate and its descriptor"]
async fn nginx_candidate_runs_through_the_service_manager() {
    let archive =
        PathBuf::from(std::env::var_os("CK_NGINX_ARCHIVE").expect("set CK_NGINX_ARCHIVE"));
    let descriptor = std::env::var_os("CK_NGINX_DESCRIPTOR").expect("set CK_NGINX_DESCRIPTOR");
    let descriptor: Value = serde_json::from_slice(&fs::read(descriptor).unwrap()).unwrap();
    let bytes = fs::read(&archive).unwrap();
    let platform = Platform::current().unwrap();
    assert_eq!(descriptor["name"], "nginx");
    assert_eq!(descriptor["os"], platform.os.as_str());
    assert_eq!(descriptor["cpu"], platform.arch.as_str());
    assert_eq!(
        descriptor["file"],
        archive.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(descriptor["size"].as_u64().unwrap(), bytes.len() as u64);
    assert_eq!(descriptor["sha256"], Sha256Digest::of(&bytes).to_string());

    let version = descriptor["version"].as_str().unwrap();
    let setup = Setup::for_runtime("nginx", &[(version, bytes)]);
    let name = RuntimeName::new("nginx").unwrap();
    let root = setup.paths.runtime_dir(&name, &ver(version));
    setup
        .runtime_service()
        .install("nginx", version, || at(NOW))
        .unwrap();
    let paths = &setup.paths;
    // An installed phpMyAdmin moves the localhost server's root to its
    // folder; a planted folder is enough, since a FastCGI peer stands in
    // for PHP.
    let web = paths.runtime_dir(&RuntimeName::new("phpmyadmin").unwrap(), &ver("5.2.3-ck1"));
    fs::create_dir_all(&web).unwrap();
    let conf = config::nginx_conf_path(paths);
    let installed = crate::install::installed(paths).unwrap();
    config::generate(paths, &installed, &[]).unwrap();
    fs::write(web.join("index.html"), b"ck-nginx-static").unwrap();
    fs::write(web.join("test.php"), b"<?php /* never served */").unwrap();
    for (name, _) in DENIED_SOURCE {
        fs::write(web.join(name), b"<?php /* never served */").unwrap();
    }
    run_candidate(paths, &root, &conf, None, "404").await;

    // A small FastCGI peer proves the generated location routes PHP over
    // FastCGI on both platforms without building another runtime in this job.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let backend_port = listener.local_addr().unwrap().port();
    let backend = tokio::spawn(fastcgi_reply(listener));
    let mut installed = installed;
    installed.extend(installed_php(&["8.5.13-ck1"]));
    config::generate(paths, &installed, &[]).unwrap();
    run_candidate(paths, &root, &conf, Some(backend_port), "200").await;
    let params = timeout(Duration::from_secs(5), backend)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // A FastCGI name-value pair is the two lengths, then the name and the
    // value back to back.
    let config_path = paths.config_dir().join("phpmyadmin").join("config.inc.php");
    let mut pair = b"CK_PMA_CONFIG".to_vec();
    pair.extend_from_slice(config_path.to_str().unwrap().as_bytes());
    assert!(
        params.windows(pair.len()).any(|window| window == pair),
        "{}",
        String::from_utf8_lossy(&params)
    );

    // The PHP location must fail closed when its configured peer is gone.
    run_candidate(paths, &root, &conf, Some(backend_port), "502").await;
}

async fn run_candidate(
    paths: &Paths,
    root: &Path,
    conf: &Path,
    backend: Option<u16>,
    expected_php_status: &str,
) {
    let (reserve, port) = loop {
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = reserve.local_addr().unwrap().port();
        if Some(port) != backend {
            break (reserve, port);
        }
    };
    let contents = fs::read_to_string(conf).unwrap();
    let original = format!("listen 127.0.0.1:{};", ports::WEB);
    assert!(contents.contains(&original));
    // The prefix covers the default server's line too.
    let mut rendered = contents.replace(
        &format!("listen 127.0.0.1:{}", ports::WEB),
        &format!("listen 127.0.0.1:{port}"),
    );
    if let Some(backend) = backend {
        let upstream = format!("server 127.0.0.1:{};", ports::php_fpm("8.5").unwrap());
        assert!(rendered.contains(&upstream));
        rendered = rendered.replace(&upstream, &format!("server 127.0.0.1:{backend};"));
    }
    layout::write_atomic(conf, rendered.as_bytes()).unwrap();
    let mut spec = crate::service::adapters::nginx(paths, root).unwrap();
    spec.port = port;
    let pid_file = paths.run_dir().join("nginx.pid");
    let log = paths.service_log(&ServiceId::new("nginx").unwrap());
    let manager = Manager::new(paths.clone(), vec![spec]).unwrap();
    drop(reserve);
    let status = manager
        .start("nginx")
        .await
        .unwrap_or_else(|err| panic!("{err}\n{}", fs::read_to_string(log).unwrap_or_default()));
    let responses = timeout(Duration::from_secs(5), async {
        let static_page = request(port, "/").await?;
        let php_page = request(port, "/test.php").await?;
        let mut denied = Vec::new();
        for (name, _) in DENIED_SOURCE {
            denied.push(request(port, &format!("/{name}")).await?);
        }
        Ok::<_, io::Error>((static_page, php_page, denied))
    })
    .await;
    let master = fs::read_to_string(&pid_file);
    let stopped = manager.stop("nginx").await.unwrap();
    assert_eq!(stopped.state, ServiceState::Stopped);
    assert!(
        !pid_file.exists(),
        "a graceful stop removes the master pidfile"
    );
    assert_eq!(master.unwrap().trim().parse::<u32>().ok(), status.pid);
    let (static_page, php_page, denied) = responses.unwrap().unwrap();
    assert!(static_page.ends_with("ck-nginx-static"), "{static_page}");
    assert!(
        php_page.starts_with(&format!("HTTP/1.1 {expected_php_status} ")),
        "{php_page}"
    );
    assert!(!php_page.contains("never served"));
    if expected_php_status == "200" {
        assert!(php_page.contains("via FastCGI"), "{php_page}");
    }
    for ((name, status), response) in DENIED_SOURCE.into_iter().zip(denied) {
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{name}: {response}"
        );
        assert!(!response.contains("never served"), "{name}");
    }
    layout::write_atomic(conf, contents.as_bytes()).unwrap();
}

async fn request(port: u16, path: &str) -> io::Result<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

/// Answers one FastCGI request and returns the bytes of its
/// `FCGI_PARAMS` records.
async fn fastcgi_reply(listener: TcpListener) -> io::Result<Vec<u8>> {
    let (mut stream, _) = listener.accept().await?;
    let mut params = Vec::new();
    loop {
        let mut header = [0; 8];
        stream.read_exact(&mut header).await?;
        let length = u16::from_be_bytes([header[4], header[5]]);
        let mut body = vec![0; usize::from(length) + usize::from(header[6])];
        stream.read_exact(&mut body).await?;
        if header[1] == 4 {
            params.extend_from_slice(&body[..usize::from(length)]);
        }
        if header[1] == 5 && length == 0 {
            break;
        }
    }
    let stdout = b"Content-Type: text/plain\r\n\r\nvia FastCGI";
    let [hi, lo] = u16::try_from(stdout.len()).unwrap().to_be_bytes();
    stream.write_all(&[1, 6, 0, 1, hi, lo, 0, 0]).await?;
    stream.write_all(stdout).await?;
    stream.write_all(&[1, 6, 0, 1, 0, 0, 0, 0]).await?;
    stream
        .write_all(&[1, 3, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok(params)
}
