use std::net::Ipv4Addr;
use std::process::Command;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::*;
use crate::config;
use crate::password::{Change, Password};
use crate::ports;
use crate::postgresql_auth::{self, Psql};
use crate::service::adapters;
use crate::service::spec::ServiceSpec;
use crate::service::{Manager, ServiceId, ServiceState};
use crate::supervisor::registry;

/// Runs the real Adminer candidate on the real PHP, PostgreSQL, Valkey and
/// Nginx through the generated configs, in an isolated profile whose data
/// folder has a space in it, on free loopback ports:
///
/// - trust mode: the Open page shows Adminer's form with no password, one
///   Login lands logged in and lists PostgreSQL's databases, and Redis
///   lists a Valkey key;
/// - another server (the private socket, another port) or another driver
///   (MySQL's `server`, SQLite) is a 403, and the static files are served;
/// - password mode: the form asks for the password, an empty or wrong one
///   is refused, the right one logs in, and the socket is still a 403;
/// - the session and the failed-login counter land in the pool's private
///   folders, never in `/tmp`.
///
/// `#[ignore]` unless `CK_ADMINER_ARCHIVE`, `CK_PHP_ARCHIVE` (8.0 or newer,
/// with `pgsql`), `CK_POSTGRESQL_ARCHIVE`, `CK_VALKEY_ARCHIVE` and
/// `CK_NGINX_ARCHIVE` name candidates, each with its descriptor beside it.
#[test]
#[ignore = "requires Adminer, PHP, PostgreSQL, Valkey and Nginx candidates"]
fn adminer_candidate_logs_in_to_postgresql_and_valkey() {
    let _spawns = test_support::spawn_guard();
    let names = ["php", "postgresql", "valkey", "nginx", "adminer"];
    let candidates: Vec<(&str, String, Vec<u8>)> = names
        .iter()
        .map(|name| {
            let (version, bytes) = candidate(name);
            (*name, version, bytes)
        })
        .collect();
    let set: Vec<(&str, &str, Vec<u8>)> = candidates
        .iter()
        .map(|(name, version, bytes)| (*name, version.as_str(), bytes.clone()))
        .collect();
    let setup = Setup::for_runtimes_short(&set);
    let standard = setup.standard();
    let service = setup.runtime_service();
    let dir = |name: &str| {
        let (_, version, _) = candidates.iter().find(|(n, ..)| *n == name).unwrap();
        standard.runtime_dir(&RuntimeName::new(name).unwrap(), &ver(version))
    };
    for (name, version, _) in &candidates {
        service.install(name, version, || at(NOW)).unwrap();
    }

    // The registry writes every config and builds the database once; the
    // test runs the same files on free ports.
    let specs = registry::load(&standard).unwrap();
    let line = specs
        .iter()
        .find_map(|spec| spec.id.as_str().strip_prefix("php-"))
        .expect("a PHP line registers")
        .replace('-', ".");
    let fpm_id = config::fpm_service_id(&line);
    let _reapers =
        ["nginx", fpm_id.as_str(), "valkey", "postgresql"].map(|id| Reaper::new(&standard, id));
    let mut free = Vec::new();
    while free.len() < 4 {
        let port = free_port();
        if !free.contains(&port) {
            free.push(port);
        }
    }
    let [pg, redis, fpm, web] = free[..] else {
        unreachable!()
    };
    let major = config::postgresql_major(&crate::install::InstalledRuntime {
        name: RuntimeName::new("postgresql").unwrap(),
        version: ver(&candidates[1].1),
    })
    .unwrap();
    layout::write_atomic(
        &config::postgresql_conf_path(&standard),
        config::render_postgresql(&standard, pg).unwrap().as_bytes(),
    )
    .unwrap();
    layout::write_atomic(
        &config::valkey_conf_path(&standard),
        config::render_valkey(&standard, redis).unwrap().as_bytes(),
    )
    .unwrap();
    let fixed_fpm = ports::php_fpm(&line).unwrap();
    let fpm_conf = config::php_fpm_conf_path(&standard, &line);
    let text = fs::read_to_string(&fpm_conf).unwrap();
    assert!(text.contains("\n[adminer]\n"), "{text}");
    layout::write_atomic(
        &fpm_conf,
        text.replace(
            &format!("listen = 127.0.0.1:{fixed_fpm}"),
            &format!("listen = 127.0.0.1:{fpm}"),
        )
        .as_bytes(),
    )
    .unwrap();
    let write_nginx = || {
        let installed = crate::install::installed(&standard).unwrap();
        let text = config::render_nginx_conf(&standard, &installed, &[]).unwrap();
        let moved = [
            (
                format!("127.0.0.1:{}", ports::WEB),
                format!("127.0.0.1:{web}"),
            ),
            (
                format!("server 127.0.0.1:{fixed_fpm};"),
                format!("server 127.0.0.1:{fpm};"),
            ),
            (
                format!("CK_ADMINER_PG_PORT {};", ports::POSTGRESQL),
                format!("CK_ADMINER_PG_PORT {pg};"),
            ),
            (
                format!("CK_ADMINER_REDIS_PORT {};", ports::VALKEY),
                format!("CK_ADMINER_REDIS_PORT {redis};"),
            ),
        ];
        let mut text = text;
        for (from, to) in moved {
            assert!(text.contains(&from), "{from}");
            text = text.replace(&from, &to);
        }
        config::write_nginx_conf(&standard, &text).unwrap();
    };
    write_nginx();

    let with_port = |spec: ServiceSpec, port: u16| ServiceSpec { port, ..spec };
    let find = |id: &str| {
        specs
            .iter()
            .find(|spec| spec.id.as_str() == id)
            .unwrap_or_else(|| panic!("{id} registers"))
            .clone()
    };
    let specs = vec![
        adapters::postgresql_on(&standard, &dir("postgresql"), &major, pg).unwrap(),
        with_port(find("valkey"), redis),
        with_port(
            adapters::php_fpm(&standard, &line, &dir("php")).unwrap(),
            fpm,
        ),
        with_port(adapters::nginx(&standard, &dir("nginx")).unwrap(), web),
    ];
    let ids: Vec<String> = specs.iter().map(|spec| spec.id.to_string()).collect();

    // Data to find through Adminer.
    let psql = |sql: &str| {
        let output = Command::new(dir("postgresql").join("bin").join("psql"))
            .env_clear()
            .args(["-X", "-w", "-At", "-h", "127.0.0.1", "-p", &pg.to_string()])
            .args(["-U", "postgres", "-c", sql])
            .output()
            .unwrap();
        assert!(output.status.success(), "{sql}: {output:?}");
    };
    let valkey = |args: &[&str]| {
        let output = Command::new(dir("valkey").join("bin").join("valkey-cli"))
            .env_clear()
            .args(["-h", "127.0.0.1", "-p", &redis.to_string()])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    let pg_server = format!("127.0.0.1:{pg}");
    let redis_server = format!("127.0.0.1:{redis}");
    let pg_open = format!("/?pgsql={pg_server}&username=postgres");
    let redis_open = format!("/?redis={redis_server}&username=");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let manager = Manager::new(standard.clone(), specs).unwrap();
        for id in &ids {
            let status = manager
                .start(id)
                .await
                .unwrap_or_else(|error| panic!("{id}: {error}\n{}", tail(&standard, id)));
            assert_eq!(status.state, ServiceState::Running, "{id}");
        }
        let ready = async {
            for _ in 0..50 {
                let output = Command::new(dir("postgresql").join("bin").join("pg_isready"))
                    .env_clear()
                    .args(["-h", "127.0.0.1", "-p", &pg.to_string()])
                    .output()
                    .unwrap();
                if output.status.success() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            panic!(
                "PostgreSQL never answered\n{}",
                tail(&standard, "postgresql")
            );
        };
        ready.await;
        psql("CREATE DATABASE ck_adminer_probe");
        valkey(&["SET", "ck:adminer:probe", "found-it"]);

        // Trust mode: no password field, one Login, the databases.
        let mut browser = Browser::new(web);
        let form = browser.get(&pg_open).await;
        assert_eq!(form.status, 403, "{}", form.body);
        assert!(form.body.contains("name='auth[username]'"), "{}", form.body);
        assert!(!form.body.contains("type='password'"), "{}", form.body);
        let page = browser
            .login(&pg_open, &form, "pgsql", "postgres", "")
            .await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains("ck_adminer_probe"), "{}", page.body);

        // Redis: one Login, then the key in database 0.
        let form = browser.get(&redis_open).await;
        assert_eq!(form.status, 403, "{}", form.body);
        let page = browser.login(&redis_open, &form, "redis", "", "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        let keys = browser.get(&format!("{redis_open}&db=0&select=data")).await;
        assert!(keys.body.contains("ck:adminer:probe"), "{}", keys.body);
        assert!(keys.body.contains("found-it"), "{}", keys.body);

        // Only our servers and drivers; the static files are served.
        let socket = standard.run_dir();
        for (uri, why) in [
            (
                format!(
                    "/?pgsql={}&username=postgres",
                    encode(socket.to_str().unwrap())
                ),
                "only CK Dev's own server",
            ),
            (
                "/?pgsql=127.0.0.1:5432&username=postgres".to_owned(),
                "only CK Dev's own server",
            ),
            (
                "/?server=127.0.0.1:3306&username=root".to_owned(),
                "only PostgreSQL and Redis",
            ),
            (
                "/?sqlite=&username=".to_owned(),
                "only PostgreSQL and Redis",
            ),
        ] {
            let refused = browser.get(&uri).await;
            assert_eq!(refused.status, 403, "{uri}: {}", refused.body);
            assert!(refused.body.contains(why), "{uri}: {}", refused.body);
        }
        let css = browser.get("/static/default.css").await;
        assert_eq!(css.status, 200, "{}", css.body);

        // Password mode: the change reaches Adminer's block; Nginx
        // restarts on it.
        let password = "pencil-Pencil-42";
        let server = Psql::on(&standard, &dir("postgresql"), pg).unwrap();
        let set = Change::Set(Password::new(password.to_owned()).unwrap());
        postgresql_auth::apply(&standard, &server, &major, &set, Duration::from_secs(10))
            .unwrap_or_else(|error| panic!("{error}\n{}", tail(&standard, "postgresql")));
        write_nginx();
        manager.stop("nginx").await.unwrap();
        manager.start("nginx").await.unwrap();

        let mut browser = Browser::new(web);
        let form = browser.get(&pg_open).await;
        assert_eq!(form.status, 403, "{}", form.body);
        assert!(form.body.contains("type='password'"), "{}", form.body);
        for wrong in ["", "wrong-password"] {
            let form = browser.get(&pg_open).await;
            let page = browser
                .login(&pg_open, &form, "pgsql", "postgres", wrong)
                .await;
            assert_eq!(page.status, 403, "{wrong:?}: {}", page.body);
            assert!(!page.body.contains("ck_adminer_probe"), "{}", page.body);
        }
        let form = browser.get(&pg_open).await;
        let page = browser
            .login(&pg_open, &form, "pgsql", "postgres", password)
            .await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains("ck_adminer_probe"), "{}", page.body);
        let refused = browser
            .get(&format!(
                "/?pgsql={}&username=postgres",
                encode(socket.to_str().unwrap())
            ))
            .await;
        assert_eq!(refused.status, 403, "{}", refused.body);

        for id in ids.iter().rev() {
            let stopped = manager.stop(id).await.unwrap();
            assert_eq!(stopped.state, ServiceState::Stopped, "{id}");
        }
    });

    // The pool's own folders hold the sessions and the failed-login
    // counter.
    let web_dir = standard.web_dir().join("adminer");
    let names = |folder: &str| -> Vec<String> {
        fs::read_dir(web_dir.join(folder))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    assert!(
        names("sessions")
            .iter()
            .any(|name| name.starts_with("sess_")),
        "{:?}",
        names("sessions")
    );
    assert!(
        names("tmp")
            .iter()
            .any(|name| name.starts_with("adminer-invalid")),
        "{:?}",
        names("tmp")
    );
    for folder in ["sessions", "tmp"] {
        layout::check_private_dir(&web_dir.join(folder)).unwrap();
    }
}

/// One HTTP/1.0 response: no chunked body to undo.
struct Response {
    status: u16,
    location: Option<String>,
    body: String,
}

/// A small cookie-keeping client for Adminer's host on `port`.
struct Browser {
    port: u16,
    cookies: Vec<(String, String)>,
}

impl Browser {
    fn new(port: u16) -> Self {
        Self {
            port,
            cookies: Vec::new(),
        }
    }

    async fn get(&mut self, uri: &str) -> Response {
        self.send("GET", uri, None).await
    }

    /// Posts Adminer's login form from `form` (its CSRF token) and follows
    /// the redirect.
    async fn login(
        &mut self,
        uri: &str,
        form: &Response,
        driver: &str,
        username: &str,
        password: &str,
    ) -> Response {
        let token = form
            .body
            .split("name='token' value='")
            .nth(1)
            .and_then(|rest| rest.split('\'').next())
            .unwrap_or_else(|| panic!("no token: {}", form.body))
            .to_owned();
        let fields = [
            ("auth[driver]", driver),
            ("auth[username]", username),
            ("auth[password]", password),
            ("auth[db]", ""),
            ("token", &token),
        ];
        let body = fields
            .iter()
            .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let posted = self.send("POST", uri, Some(&body)).await;
        assert_eq!(posted.status, 303, "{}", posted.body);
        let location = posted.location.expect("a login redirects");
        self.get(&format!("/{}", location.trim_start_matches('/')))
            .await
    }

    async fn send(&mut self, method: &str, uri: &str, form: Option<&str>) -> Response {
        let cookie = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut request = format!(
            "{method} {uri} HTTP/1.0\r\nHost: {}\r\n",
            crate::adminer::HOST
        );
        if !cookie.is_empty() {
            request.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        if let Some(form) = form {
            request.push_str(&format!(
                "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
                form.len()
            ));
        } else {
            request.push_str("\r\n");
        }
        let raw = timeout(Duration::from_secs(20), async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
            stream.write_all(request.as_bytes()).await?;
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await?;
            Ok::<_, io::Error>(raw)
        })
        .await
        .unwrap()
        .unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("no status: {text}"));
        let mut location = None;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("location") {
                location = Some(value.to_owned());
            } else if name.eq_ignore_ascii_case("set-cookie") {
                let pair = value.split(';').next().unwrap_or_default();
                if let Some((name, value)) = pair.split_once('=') {
                    self.cookies.retain(|(kept, _)| kept != name);
                    if value != "deleted" {
                        self.cookies.push((name.to_owned(), value.to_owned()));
                    }
                }
            }
        }
        Response {
            status,
            location,
            body: body.to_owned(),
        }
    }
}

/// `application/x-www-form-urlencoded`, every byte but the unreserved ones
/// escaped.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn tail(standard: &Paths, id: &str) -> String {
    let path = standard.service_log(&ServiceId::new(id).unwrap());
    match fs::read_to_string(&path) {
        Ok(log) => log.lines().rev().take(15).collect::<Vec<_>>().join("\n"),
        Err(_) => format!("(no log at {})", path.display()),
    }
}
