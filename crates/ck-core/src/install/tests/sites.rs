use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::*;
use crate::catalog::schema::Sha256Digest;
use crate::config;
use crate::ports;
use crate::service::restart::NginxCheck;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::{layout, logs, site};

/// Round 23's contract: one real Nginx serves every site on its own PHP
/// line by `Host`, exactly as the generated config spells it. Two small
/// FastCGI peers stand in for the two installed lines — the routing, not
/// PHP itself, is what this proves; the PHP build jobs prove the lines.
/// A site whose line is not installed answers 503, phpMyAdmin answers on
/// `localhost`, and a host nothing serves gets its connection closed by
/// the default server. Each request is written to its own site's access
/// log, which the log reader returns by the site's id. A custom URL
/// rewrite serves, and `nginx -t` passes a good candidate while this Nginx
/// holds its port and refuses a bad one by line.
#[tokio::test]
#[ignore = "requires a locally built or CI-built Nginx candidate and its descriptor"]
async fn nginx_routes_each_site_to_its_own_line_by_host() {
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

    // The site roots, inside the profile's home: real folders with an
    // index.php, so the generated `try_files` finds what it hands to PHP.
    // The missing-line site's root exists too — the store requires one —
    // but holds nothing, because its 503 stub never reads from it.
    let alpha_root = paths.home.join("alpha");
    let zulu_root = paths.home.join("zulu");
    let legacy_root = paths.home.join("legacy");
    fs::create_dir_all(&alpha_root).unwrap();
    fs::create_dir_all(&zulu_root).unwrap();
    fs::create_dir_all(&legacy_root).unwrap();
    let custom_root = paths.home.join("custom");
    fs::create_dir_all(&custom_root).unwrap();
    fs::write(alpha_root.join("index.php"), b"<?php echo 'alpha';").unwrap();
    fs::write(zulu_root.join("index.php"), b"<?php echo 'zulu';").unwrap();
    // zulu has no front controller: `/api/config` runs `api/config.php`,
    // and `/api` (a folder) still redirects to `/api/`.
    fs::create_dir_all(zulu_root.join("api")).unwrap();
    fs::write(zulu_root.join("api/config.php"), b"<?php echo 'config';").unwrap();

    // Sites on two installed lines, one with its own rewrite rules, one on
    // a missing line, plus the phpMyAdmin files the default server serves.
    let sites = vec![
        site::Site {
            slug: "alpha".to_owned(),
            root: alpha_root,
            php_line: "8.5".to_owned(),
            rewrite: site::Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        },
        site::Site {
            slug: "zulu".to_owned(),
            root: zulu_root,
            php_line: "8.4".to_owned(),
            rewrite: site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        },
        site::Site {
            slug: "legacy".to_owned(),
            root: legacy_root,
            php_line: "8.2".to_owned(),
            rewrite: site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        },
        site::Site {
            slug: "custom".to_owned(),
            root: custom_root,
            php_line: "8.5".to_owned(),
            rewrite: site::Rewrite::Custom {
                rules: "location = /ping {\n    return 200 \"pong\";\n}\n".to_owned(),
            },
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        },
    ];
    site::save(paths, &sites).unwrap();

    let installed = installed_php(&["8.5.13-ck1", "8.4.8"]);
    config::generate(paths, &installed, &sites).unwrap();
    let conf = config::nginx_conf_path(paths);
    // After the generation, the default server's folder exists.
    let web = paths.web_dir().join("phpmyadmin");
    fs::write(web.join("index.html"), b"ck-nginx-static").unwrap();

    // Two FastCGI peers on free ports answer for the two lines, so every
    // site's request can be told apart by which peer served it.
    let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let alpha_port = first.local_addr().unwrap().port();
    let second = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let zulu_port = second.local_addr().unwrap().port();
    let alpha_peer = tokio::spawn(fastcgi_says(first, "line 8.5", 1));
    let zulu_peer = tokio::spawn(fastcgi_says(second, "line 8.4", 2));

    // The web port moves to a free port too, away from both peers, and
    // the two upstream ports the config pins move to the peers.
    let (reserve, web_port) = loop {
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = reserve.local_addr().unwrap().port();
        if port != alpha_port && port != zulu_port {
            break (reserve, port);
        }
    };
    let contents = fs::read_to_string(&conf).unwrap();
    let moved = |contents: &str| {
        // The prefix covers the default server's line too.
        let mut rendered = contents.replace(
            &format!("listen 127.0.0.1:{}", ports::WEB),
            &format!("listen 127.0.0.1:{web_port}"),
        );
        for (line, peer) in [("8.5", alpha_port), ("8.4", zulu_port)] {
            let pinned = format!(
                "server 127.0.0.1:{};",
                ports::php_fpm(line).expect("the line has a fixed port")
            );
            assert!(rendered.contains(&pinned), "no upstream for line {line}");
            rendered = rendered.replace(&pinned, &format!("server 127.0.0.1:{peer};"));
        }
        rendered
    };
    layout::write_atomic(&conf, moved(&contents).as_bytes()).unwrap();

    let mut spec = crate::service::adapters::nginx(paths, &root).unwrap();
    spec.port = web_port;
    let program = spec.program.clone();
    let pid_file = paths.run_dir().join("nginx.pid");
    let log = paths.service_log(&ServiceId::new("nginx").unwrap());
    let manager = Manager::new(paths.clone(), vec![spec]).unwrap();
    drop(reserve);
    let status = manager
        .start("nginx")
        .await
        .unwrap_or_else(|err| panic!("{err}\n{}", fs::read_to_string(log).unwrap_or_default()));

    let responses = timeout(Duration::from_secs(5), async {
        let alpha_page = request_site(web_port, "alpha.test", "/").await?;
        let zulu_page = request_site(web_port, "zulu.test", "/").await?;
        let zulu_clean = request_site(web_port, "zulu.test", "/api/config").await?;
        let zulu_folder = request_site(web_port, "zulu.test", "/api").await?;
        let zulu_missing = request_site(web_port, "zulu.test", "/api/missing").await?;
        let legacy_page = request_site(web_port, "legacy.test", "/").await?;
        let custom_page = request_site(web_port, "custom.test", "/ping").await?;
        let admin_page = request_site(web_port, "localhost", "/").await?;
        // The default server answers 444: the connection closes with no
        // response, which a reset reads as too.
        let unknown_page = request_site(web_port, "other.test", "/")
            .await
            .unwrap_or_default();
        Ok::<_, std::io::Error>((
            alpha_page,
            (zulu_page, zulu_clean, zulu_folder, zulu_missing),
            legacy_page,
            custom_page,
            admin_page,
            unknown_page,
        ))
    })
    .await;

    // A candidate is checked beside the running Nginx, on its own port.
    let candidate = paths.run_dir().join("candidate.conf");
    let check = NginxCheck {
        program,
        prefix: paths.data.clone(),
        conf: candidate.clone(),
    };
    let write_candidate = |sites: &[site::Site]| {
        let text = moved(&config::render_nginx_conf(paths, &installed, sites).unwrap());
        layout::write_atomic(&candidate, text.as_bytes()).unwrap();
        text
    };
    write_candidate(&sites);
    check.run().unwrap();
    let mut broken = sites.clone();
    broken[3].rewrite = site::Rewrite::Custom {
        rules: "rewite ^ /index.php last;\n".to_owned(),
    };
    let text = write_candidate(&broken);
    let bad_line = 1 + text
        .lines()
        .position(|line| line.contains("rewite"))
        .unwrap();
    let refused = check.run().unwrap_err().to_string();
    assert!(refused.contains("unknown directive"), "{refused}");
    assert!(
        refused.ends_with(&format!("{}:{bad_line}", candidate.display())),
        "{refused}"
    );

    let master = fs::read_to_string(&pid_file);
    let stopped = manager.stop("nginx").await.unwrap();
    assert_eq!(stopped.state, ServiceState::Stopped);
    assert!(
        !pid_file.exists(),
        "a graceful stop removes the master pidfile"
    );
    assert_eq!(master.unwrap().trim().parse::<u32>().ok(), status.pid);

    let (
        alpha_page,
        (zulu_page, zulu_clean, zulu_folder, zulu_missing),
        legacy_page,
        custom_page,
        admin_page,
        unknown_page,
    ) = responses.unwrap().expect("every request answered");
    assert!(
        custom_page.starts_with("HTTP/1.1 200 ") && custom_page.contains("pong"),
        "a custom rule serves: {custom_page}"
    );
    assert!(
        zulu_clean.starts_with("HTTP/1.1 200 ") && zulu_clean.contains("line 8.4"),
        "an extensionless path runs its .php file: {zulu_clean}"
    );
    assert!(
        zulu_folder.starts_with("HTTP/1.1 301 ") && zulu_folder.contains("/api/"),
        "a folder without its slash still redirects: {zulu_folder}"
    );
    assert!(
        zulu_missing.starts_with("HTTP/1.1 404 "),
        "a path with no file and no .php file is 404: {zulu_missing}"
    );
    assert!(
        alpha_page.contains("line 8.5"),
        "alpha must reach its own line: {alpha_page}"
    );
    assert!(
        zulu_page.contains("line 8.4"),
        "zulu must reach its own line: {zulu_page}"
    );
    assert!(
        legacy_page.starts_with("HTTP/1.1 503 "),
        "a missing line answers 503, not a wrong line: {legacy_page}"
    );
    assert!(
        admin_page.contains("ck-nginx-static"),
        "localhost reaches phpMyAdmin: {admin_page}"
    );
    assert!(
        unknown_page.is_empty(),
        "an unknown host gets no page: {unknown_page}"
    );

    // Each site's request lands in that site's own access log, read back
    // through the log reader; the unknown host lands in none.
    for (slug, status) in [("alpha", " 200 "), ("zulu", " 200 "), ("legacy", " 503 ")] {
        let id = format!("site:{slug}:access");
        let chunk = logs::tail(paths, &id, logs::MAX_READ_BYTES).unwrap();
        let requests = if slug == "zulu" { 4 } else { 1 };
        assert_eq!(chunk.lines.len(), requests, "{slug}: {:?}", chunk.lines);
        let line = &chunk.lines[0].text;
        assert!(line.contains("\"GET / HTTP/1.1\""), "{slug}: {line}");
        assert!(line.contains(status), "{slug}: {line}");
    }
    for slug in ["alpha", "legacy", "zulu"] {
        assert!(paths.site_error_log(slug).is_file(), "{slug}");
    }
    assert!(!paths.site_access_log("other").exists());

    layout::write_atomic(&conf, contents.as_bytes()).unwrap();
    timeout(Duration::from_secs(5), alpha_peer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), zulu_peer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// One HTTP request naming the site it asks for, the way a browser does.
async fn request_site(port: u16, host: &str, path: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

/// The FastCGI peer's half: for each of `requests` connections, reads one
/// request's records, then answers with `marker` as the page body, so each
/// site's line can be told apart.
async fn fastcgi_says(
    listener: TcpListener,
    marker: &'static str,
    requests: usize,
) -> std::io::Result<()> {
    for _ in 0..requests {
        fastcgi_answer(&listener, marker).await?;
    }
    Ok(())
}

async fn fastcgi_answer(listener: &TcpListener, marker: &'static str) -> std::io::Result<()> {
    let (mut stream, _) = listener.accept().await?;
    loop {
        let mut header = [0; 8];
        stream.read_exact(&mut header).await?;
        let length = u16::from_be_bytes([header[4], header[5]]);
        let mut body = vec![0; usize::from(length) + usize::from(header[6])];
        stream.read_exact(&mut body).await?;
        if header[1] == 5 && length == 0 {
            break;
        }
    }
    let stdout = format!("Content-Type: text/plain\r\n\r\n{marker}");
    let bytes = stdout.as_bytes();
    let [hi, lo] = u16::try_from(bytes.len()).unwrap().to_be_bytes();
    stream.write_all(&[1, 6, 0, 1, hi, lo, 0, 0]).await?;
    stream.write_all(bytes).await?;
    stream.write_all(&[1, 6, 0, 1, 0, 0, 0, 0]).await?;
    stream
        .write_all(&[1, 3, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok(())
}
