//! One handler per command. Each prints its own success output (text, or one
//! `output::Document` with `--json`); `main` prints errors and sets the exit
//! code.
//!
//! - `status`, `paths` and `supervisor stop` never start the supervisor.
//! - `start` and `stop` start it through `client::ensure`, and are idempotent.
//! - Text status: `Supervisor: running (pid N)` or `Supervisor: not running`,
//!   then a table with the columns `SERVICE STATE PID PORT SINCE`. `status`
//!   with no supervisor is not an error.

use ck_core::ipc::endpoint::Endpoint;
use ck_core::ipc::protocol::ServiceStatus;
use ck_core::paths::BuildKind;
use ck_core::{ErrorCode, Paths, Result, client, supervisor};

use ck_core::mysql_auth;
use ck_core::password::{Change, Password};
use ck_core::php_settings::{self, PhpCheckTarget, PhpSettings};
use ck_core::postgresql_auth;
use ck_core::service::RestartReport;
use ck_core::service::restart::{SettingsChange, apply_settings};

use crate::output::{
    self, PathsBody, PhpExtensionsBody, PhpSettingsBody, ServiceBody, StatusBody, SupervisorBody,
    SupervisorStopBody,
};

#[cfg(feature = "net")]
use std::time::SystemTime;

#[cfg(feature = "net")]
use crate::output::{InstallBody, InstalledBody, RuntimeBody};
#[cfg(feature = "net")]
use ck_core::catalog::trust::{CATALOG_URL, Trust};
#[cfg(feature = "net")]
use ck_core::download::transport::Transport;
#[cfg(feature = "net")]
use ck_core::layout;
#[cfg(feature = "net")]
use ck_core::runtime::{self, RuntimeService};
use ck_core::service::restart::Live;
#[cfg(feature = "net")]
use ck_core::service::restart::{self, Around};

/// `ck status [--json]`
pub async fn status(paths: &Paths, json: bool) -> Result<()> {
    let body = match client::connect(paths).await {
        Ok(mut client) => {
            let hello = client.hello();
            let supervisor = SupervisorBody {
                pid: hello.pid,
                version: hello.version.clone(),
            };
            let reply = client.status().await?;
            StatusBody {
                supervisor: Some(supervisor),
                services: reply.services,
            }
        }
        Err(error) if error.code() == ErrorCode::SupervisorUnavailable => StatusBody {
            supervisor: None,
            services: Vec::new(),
        },
        Err(error) => return Err(error),
    };

    if json {
        return output::print_ok(body);
    }
    let headline = match &body.supervisor {
        Some(supervisor) => format!("Supervisor: running (pid {})", supervisor.pid),
        None => "Supervisor: not running".to_owned(),
    };
    output::print_line(&headline)?;
    output::print_line(&output::status_table(&body.services))
}

/// `ck start <service> [--json]`
pub async fn start(paths: &Paths, service: &str, json: bool) -> Result<()> {
    let mut client = client::ensure(paths).await?;
    let status = client.start(service).await?;
    print_service(status, json)
}

/// `ck stop <service> [--json]`
pub async fn stop(paths: &Paths, service: &str, json: bool) -> Result<()> {
    let mut client = client::ensure(paths).await?;
    let status = client.stop(service).await?;
    print_service(status, json)
}

/// `ck restart <service> [--json]`: stop, then start, on one connection.
/// The state printed is the one after the start; a failed start keeps the
/// service in the ones the app brings back at its next launch.
pub async fn restart_service(paths: &Paths, service: &str, json: bool) -> Result<()> {
    let status =
        ck_core::service::restart::restart_service(&mut live(paths), paths, service).await?;
    print_service(status, json)
}

/// The result of `start`, `stop` or `restart`: the service's state after
/// it.
fn print_service(service: ServiceStatus, json: bool) -> Result<()> {
    if json {
        output::print_ok(ServiceBody { service })
    } else {
        output::print_line(&output::service_line(&service))
    }
}

/// Stops the supervisor, starts it again so the stores are rendered, and
/// puts back exactly the services that were running (`ck apply`). A service
/// that does not come back is printed as `<service>: <reason>`; the rest
/// still run, and the command then exits non-zero (6, start failed) so a
/// script never reads a partial restart as success. With `--json` the one
/// document printed is then the error, whose message names each failure.
pub async fn apply(paths: &Paths, json: bool) -> Result<()> {
    let mut session = live(paths);
    let report = ck_core::service::apply(&mut session).await?;
    if json {
        if report.failed.is_empty() {
            return output::print_ok(output::ApplyBody::new(&report));
        }
    } else {
        output::print_line(&output::apply_headline(&report))?;
        for failure in &report.failed {
            output::print_line(&format!("{}: {}", failure.service, failure.reason))?;
        }
        output::print_line(&output::status_table(&report.services))?;
    }
    report.problem().map_or(Ok(()), Err)
}

/// `ck php …` answers on Linux only so far, as the window's PHP
/// settings do: PHP-FPM is built and tested there (D26).
fn php_supported() -> Result<()> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err(ck_core::Error::Internal(
            "PHP's settings are not supported on this OS yet (D26)".to_owned(),
        ))
    }
}

/// The line's form, refused when the line has no installed build to list.
fn php_info(paths: &Paths, line: &str) -> Result<php_settings::PhpSettingsInfo> {
    let info = php_settings::info(paths, line)?;
    if info.extensions.is_empty() {
        return Err(ck_core::Error::Internal(format!(
            "PHP {line} is not installed, or its build lists no extensions"
        )));
    }
    Ok(info)
}

/// `ck php ext list <line> [--json]`: every extension of the line's build,
/// its class and whether it is on.
pub fn php_ext_list(paths: &Paths, line: &str, json: bool) -> Result<()> {
    php_supported()?;
    let info = php_info(paths, line)?;
    if json {
        return output::print_ok(PhpExtensionsBody {
            line: info.line,
            extensions: info.extensions,
        });
    }
    output::print_line(&output::extension_table(&info.extensions))
}

/// `ck php ext enable|disable <line> <name> [--json]`, applied like the
/// window's Save ([`apply_php`]).
pub async fn php_ext(paths: &Paths, line: &str, name: &str, on: bool, json: bool) -> Result<()> {
    php_supported()?;
    let info = php_info(paths, line)?;
    let mut settings = info.settings;
    php_settings::choose_extension(&mut settings, &info.extensions, name, on)?;
    let state = if on { "on" } else { "off" };
    apply_php(paths, line, settings, json, &format!("{name} is {state}")).await
}

/// `ck php set <line> <key> <value> [--json]`: one typed php.ini value by
/// its PHP name (`default` clears it), applied like the window's Save
/// ([`apply_php`]).
pub async fn php_set(paths: &Paths, line: &str, key: &str, value: &str, json: bool) -> Result<()> {
    php_supported()?;
    let mut settings = php_settings::get(paths, line)?;
    php_settings::set_ini(&mut settings.ini, key, value)?;
    let done = if value.eq_ignore_ascii_case("default") {
        format!("{key} is back to its default")
    } else {
        format!("{key} is {}", ck_core::error::escape_untrusted(value))
    };
    apply_php(paths, line, settings, json, &done).await
}

/// `ck postgresql password set|clear [--json]`: `set` reads the password as
/// one line from stdin, so it never reaches an argument;
/// `postgresql_auth::apply_running` applies it by a reload and puts the
/// previous login back when the check fails.
pub async fn postgresql_password(paths: &Paths, set: bool, json: bool) -> Result<()> {
    let change = if set {
        Change::Set(read_password()?)
    } else {
        Change::Clear
    };
    postgresql_auth::apply_running(&mut live(paths), paths, &change).await?;
    let status = postgresql_auth::status(paths)?;
    if json {
        return output::print_ok(status);
    }
    output::print_line(if status.password {
        "PostgreSQL: 127.0.0.1 asks for the password; the private socket does not"
    } else {
        "PostgreSQL: no password on 127.0.0.1"
    })
}

/// `ck mysql password set|clear [--json]`: `set` reads the password as one
/// line from stdin, so it never reaches an argument;
/// `mysql_auth::apply_running` applies it while MySQL runs and puts the
/// previous login back when the check fails.
pub async fn mysql_password(paths: &Paths, set: bool, json: bool) -> Result<()> {
    let change = if set {
        Change::Set(read_password()?)
    } else {
        Change::Clear
    };
    mysql_auth::apply_running(&mut live(paths), paths, &change).await?;
    let status = mysql_auth::status(paths)?;
    if json {
        return output::print_ok(status);
    }
    output::print_line(if status.password {
        "MySQL: root on 127.0.0.1 asks for the password; the private socket does not"
    } else {
        "MySQL: no password for root on 127.0.0.1"
    })
}

/// One line from stdin, without its line break, as a checked password.
fn read_password() -> Result<Password> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    std::io::stdin()
        .take(4096)
        .read_to_end(&mut bytes)
        .map_err(|e| ck_core::Error::os("read the password from stdin", e))?;
    let line = bytes
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let text = String::from_utf8(line.to_vec())
        .map_err(|_| ck_core::Error::Internal("the password is not valid UTF-8 text".to_owned()))?;
    Ok(Password::new(text)?)
}

/// Saves `settings` for `line` through `restart::apply_settings`: the
/// engine restarts, and the settings are kept only when PHP and the
/// services that ran accept them. A service that did not come back
/// otherwise is printed as `<service>: <reason>` and exits non-zero, as
/// `ck apply` does.
async fn apply_php(
    paths: &Paths,
    line: &str,
    settings: PhpSettings,
    json: bool,
    done: &str,
) -> Result<()> {
    let change = SettingsChange::Php {
        line: line.to_owned(),
        settings: settings.clone(),
    };
    let report = apply_settings(&mut live(paths), paths, &change, PhpCheckTarget::run).await?;
    let problem = report.as_ref().and_then(RestartReport::problem);
    if json {
        if let Some(problem) = problem {
            return Err(problem);
        }
        return output::print_ok(PhpSettingsBody {
            line: line.to_owned(),
            settings,
        });
    }
    output::print_line(&format!("PHP {line}: {done}"))?;
    for failure in report.iter().flat_map(|report| &report.failed) {
        output::print_line(&format!("{}: {}", failure.service, failure.reason))?;
    }
    problem.map_or(Ok(()), Err)
}

/// `ck supervisor stop [--json]`. Not an error when none is running.
pub async fn supervisor_stop(paths: &Paths, json: bool) -> Result<()> {
    let was_running = client::shutdown(paths).await?;
    if json {
        return output::print_ok(SupervisorStopBody { was_running });
    }
    output::print_line(if was_running {
        "Supervisor: stopped"
    } else {
        "Supervisor: not running"
    })
}

/// The engine session every restart uses. With `ck-certs` (the default,
/// and every shipped binary) its preflight checks the CA's profile too, as
/// the supervisor start does, so a CA the start would refuse stops
/// nothing; a cross-target lint build has no CA check to run.
#[cfg(feature = "certs")]
fn live(paths: &Paths) -> Live<'_> {
    Live::new(paths).with_ca_check(ck_certs::validate_ca_profile)
}

#[cfg(not(feature = "certs"))]
fn live(paths: &Paths) -> Live<'_> {
    Live::new(paths)
}

/// `ck supervisor run [--detached]`, hidden: `ck_core::supervisor::run`.
/// `main` has already detached it when asked.
pub async fn supervisor_run(paths: Paths) -> Result<()> {
    // The provider that issues the local CA and the sites' certificates is
    // the real one whenever this build carries `ck-certs` (the default, and
    // every shipped binary); a cross-target lint build runs with the
    // no-op one and simply renders no HTTPS blocks.
    #[cfg(feature = "certs")]
    let provider = ck_certs::RcgenProvider;
    #[cfg(not(feature = "certs"))]
    let provider = ck_core::certs::NoCerts;
    supervisor::run(paths, &provider).await
}

/// The root-side half of `ck trust sync` (hidden, Linux only so far, D26):
/// read the profile's CA once (`hosts::read_helper_input`), prove those
/// bytes carry CK Dev's `.test`-only profile, then install exactly them
/// into the system's local certificate folder. One read, one install:
/// nothing can change under the path between the two, and nothing here
/// elevates — the sync that launched this did.
#[cfg(all(target_os = "linux", feature = "certs"))]
pub fn trust_apply(ca: &std::path::Path) -> Result<()> {
    let bytes = ck_core::hosts::read_helper_input(ca)?;
    ck_certs::validate_ca_bytes(&bytes, ca)?;
    ck_core::trust::install(&bytes)?;
    output::print_line("ck trust: the CA is installed")
}

/// The root-side half of `ck trust remove` (hidden, Linux only so far):
/// takes CK Dev's one file back out of the system store and refreshes the
/// bundle. Nothing here elevates — the removal that launched this did.
#[cfg(all(target_os = "linux", feature = "certs"))]
pub fn trust_remove_helper() -> Result<()> {
    ck_core::trust::remove()?;
    output::print_line("ck trust: the CA is removed")
}

/// `ck paths [--json]`. Creates nothing, so it is safe with a release binary.
pub fn paths(paths: Paths, json: bool) -> Result<()> {
    let endpoint = Endpoint::locate(&paths.data)?.map(|endpoint| endpoint.to_string());
    let body = PathsBody {
        build: BuildKind::current(),
        profile: paths.profile,
        home: paths.home,
        data: paths.data,
        endpoint,
    };

    if json {
        return output::print_ok(body);
    }
    let endpoint = body
        .endpoint
        .as_deref()
        .unwrap_or("none (the data folder does not exist yet)");
    let lines = [
        format!("Build:    {}", output::build_name(body.build)),
        format!("Profile:  {}", output::profile_name(body.profile)),
        format!("Home:     {}", body.home.display()),
        format!("Data:     {}", body.data.display()),
        format!("Endpoint: {endpoint}"),
    ];
    output::print_line(&lines.join("\n"))
}

/// The root-side half of `ck hosts sync` (hidden, Linux only so far, D26):
/// validate the rendered block against the user's site store, then merge it
/// into the hosts file. Nothing here elevates — the sync that launched
/// this did — and the helper only reads the two files it is given
/// (`hosts::read_helper_input`) and writes the one hosts file, exactly as
/// its tests describe.
#[cfg(target_os = "linux")]
pub fn hosts_apply(rendered: &std::path::Path, sites: &std::path::Path) -> Result<()> {
    let hosts = std::path::Path::new(ck_core::hosts::HOSTS_FILE);
    match ck_core::hosts::apply(rendered, sites, hosts)? {
        ck_core::hosts::ApplySummary::Applied => {
            output::print_line("ck hosts: the block is in place")
        }
        ck_core::hosts::ApplySummary::AlreadyCurrent => {
            output::print_line("ck hosts: the file already holds the block")
        }
    }
}

/// One site as the site commands report it.
fn site_body(paths: &Paths, site: &ck_core::site::Site) -> output::SiteBody {
    output::SiteBody {
        slug: site.slug.clone(),
        domain: site.domain(),
        root: site.root.display().to_string(),
        web_dir: site.web_dir.clone(),
        php_line: site.php_line.clone(),
        php_installed: ck_core::site::line_installed(paths, &site.php_line),
        node: site.node.clone(),
        startup: site.startup.as_ref().and_then(|command| {
            Some(output::StartupBody {
                service: ck_core::site::startup::service_id(&site.slug)
                    .ok()?
                    .to_string(),
                port: command.port,
            })
        }),
        rewrite: site.rewrite.preset_id(),
        https: site.https,
        folder_problem: site.folder_problem(paths).map(str::to_owned),
    }
}

/// `ck site list [--json]`. Every site with its domain, line, folders and
/// HTTPS.
pub fn site_list(paths: Paths, json: bool) -> Result<()> {
    let sites = ck_core::site::load(&paths)?;
    let found: Vec<output::SiteBody> = sites.iter().map(|site| site_body(&paths, site)).collect();
    if json {
        return output::print_ok(output::SitesBody { sites: found });
    }
    if found.is_empty() {
        return output::print_line("no sites; add one with ck site add <slug> <root>");
    }
    let lines: Vec<String> = found
        .iter()
        .map(|site| {
            let line = if site.php_installed {
                format!("php {}", site.php_line)
            } else {
                format!(
                    "php {} (not installed; the site answers 503)",
                    site.php_line
                )
            };
            let web_dir = if site.web_dir.is_empty() {
                String::new()
            } else {
                format!("  serves {}", site.web_dir)
            };
            // The default goes unsaid.
            let rewrite = match site.rewrite {
                "clean_urls" => String::new(),
                preset => format!("  rewrite {}", preset.replace('_', "-")),
            };
            let https = if site.https { "" } else { "  http only" };
            let node = site
                .node
                .as_ref()
                .map(|major| format!("  node {major}"))
                .unwrap_or_default();
            let startup = site
                .startup
                .as_ref()
                .map(|command| match command.port {
                    Some(port) => format!("  start-up {} (port {port})", command.service),
                    None => format!("  start-up {}", command.service),
                })
                .unwrap_or_default();
            let problem = site
                .folder_problem
                .as_ref()
                .map(|reason| format!("  not served (503): {reason}"))
                .unwrap_or_default();
            format!(
                "{}  {}{}  {}{}{}{}{}{}",
                site.domain, line, node, site.root, web_dir, rewrite, https, startup, problem
            )
        })
        .collect();
    output::print_line(&lines.join("\n"))
}

/// What `ck site add` was asked to add.
pub struct NewSite<'a> {
    pub slug: &'a str,
    pub root: &'a std::path::Path,
    /// `None` defaults to the newest installed line.
    pub php_line: Option<&'a str>,
    /// A preset's id.
    pub rewrite: &'a str,
    pub web_dir: String,
    pub https: bool,
}

/// `ck site add`: add one site, `--php` defaulting to the newest installed
/// line. The site is served at the next supervisor start.
pub fn site_add(paths: Paths, new: NewSite<'_>, json: bool) -> Result<()> {
    let line = match new.php_line {
        Some(line) => line.to_owned(),
        None => ck_core::site::newest_installed_line(&paths).ok_or_else(|| {
            ck_core::Error::Internal(
                "no PHP line is installed to default to; pass --php <line> or install PHP first"
                    .to_owned(),
            )
        })?,
    };
    let site = ck_core::site::add(
        &paths,
        ck_core::site::Site {
            slug: new.slug.to_owned(),
            root: new.root.to_path_buf(),
            php_line: line,
            rewrite: ck_core::site::Rewrite::from_preset(new.rewrite, None)?,
            web_dir: new.web_dir,
            https: new.https,
            node: None,
            startup: None,
        },
    )?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    output::print_line(&format!(
        "{} added on php {}; it serves at the next supervisor start \
         (ck supervisor stop, then ck start) and its hosts line lands with \
         `ck hosts sync`",
        site.domain(),
        site.php_line
    ))
}

/// `ck site dir`: change a site's directory and, when given, its running
/// directory (the stored one is kept otherwise), served at the next
/// supervisor start.
pub fn site_dir(
    paths: Paths,
    slug: &str,
    root: std::path::PathBuf,
    web_dir: Option<String>,
    json: bool,
) -> Result<()> {
    let site = ck_core::site::set_dirs(&paths, slug, root, web_dir)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    output::print_line(&format!(
        "{} now serves {}; the change serves at the next supervisor start (ck apply)",
        site.domain(),
        site.web_root().display()
    ))
}

/// `ck site https on|off`: served at the next supervisor start. Off keeps
/// the local CA and the trust stores as they are.
pub fn site_https(paths: Paths, slug: &str, https: bool, json: bool) -> Result<()> {
    let site = ck_core::site::set_https(&paths, slug, https)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    let now = if site.https {
        "answers over HTTPS too"
    } else {
        "answers over HTTP only"
    };
    output::print_line(&format!(
        "{} {now} from the next supervisor start (ck apply)",
        site.domain()
    ))
}

/// `ck site rewrite`: a preset, or custom rules read from `file`, served at
/// the next supervisor start.
pub fn site_rewrite(
    paths: Paths,
    slug: &str,
    preset: Option<&str>,
    file: Option<&std::path::Path>,
    json: bool,
) -> Result<()> {
    let rules = file
        .map(|file| std::fs::read_to_string(file).map_err(|e| ck_core::Error::io("read", file, e)))
        .transpose()?;
    let rewrite = ck_core::site::Rewrite::from_preset(preset.unwrap_or("custom"), rules)?;
    let site = ck_core::site::set_rewrite(&paths, slug, rewrite)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    output::print_line(&format!(
        "{} has its new URL rewrite from the next supervisor start (ck apply)",
        site.domain()
    ))
}

/// `ck site line`: change a site's PHP line, served at the next
/// supervisor start.
pub fn site_line(paths: Paths, slug: &str, line: &str, json: bool) -> Result<()> {
    let site = ck_core::site::set_line(&paths, slug, line)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    output::print_line(&format!(
        "{} now runs php {}; the change serves at the next supervisor start",
        site.domain(),
        site.php_line
    ))
}

/// `ck site node`: the Node major of the terminal commands in a site's
/// folder, or none. They read it right away.
pub fn site_node(paths: Paths, slug: &str, major: Option<&str>, json: bool) -> Result<()> {
    let site = ck_core::site::set_node(&paths, slug, major)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    let now = match &site.node {
        Some(major) => format!("now uses Node {major} in its folder"),
        None => "has no Node version of its own now".to_owned(),
    };
    output::print_line(&format!("{} {now}", site.domain()))
}

/// `ck site startup`: the site's start-up command from the script in
/// `file`, with the port it listens on, or none without a file. It runs
/// from the next supervisor start.
pub fn site_startup(
    paths: Paths,
    slug: &str,
    file: Option<&std::path::Path>,
    port: Option<u16>,
    json: bool,
) -> Result<()> {
    let startup = file
        .map(|file| {
            std::fs::read_to_string(file)
                .map_err(|e| ck_core::Error::io("read", file, e))
                .map(|script| ck_core::site::Startup { script, port })
        })
        .transpose()?;
    let site = ck_core::site::set_startup(&paths, slug, startup)?;
    if json {
        return output::print_ok(site_body(&paths, &site));
    }
    let now = match &site.startup {
        Some(_) => "runs its start-up command",
        None => "runs no start-up command",
    };
    output::print_line(&format!(
        "{} {now} from the next supervisor start (ck apply)",
        site.domain()
    ))
}

/// `ck site remove`: take a site out of the list and stop its start-up
/// command when the engine runs one (on Unix also one cleared but not yet
/// applied); its config and hosts line disappear
/// at the next supervisor start and sync. A command that cannot be stopped
/// is reported on stderr and never undoes the removal.
pub async fn site_remove(paths: Paths, slug: &str, json: bool) -> Result<()> {
    let site = ck_core::site::remove(&paths, slug)?;
    if cfg!(unix) || site.startup.is_some() {
        let id = ck_core::site::startup::service_id(&site.slug)?;
        if let Err(error) =
            ck_core::service::restart::stop_removed(&mut Live::new(&paths), &paths, &id).await
        {
            output::print_warning(&format!(
                "{slug}'s start-up command is still running ({error}); `{} stop {id}` stops it",
                ck_core::branding::COMMAND
            ));
        }
    }
    if json {
        return output::print_ok(output::SyncBody {
            status: "removed".to_owned(),
        });
    }
    output::print_line(&format!(
        "{slug} removed; `ck hosts sync` takes its hosts line back out"
    ))
}

/// `ck hosts status`: whether the system hosts file holds the sites'
/// current block.
#[cfg(target_os = "linux")]
pub fn hosts_status(paths: Paths, json: bool) -> Result<()> {
    let sites = ck_core::site::load(&paths)?;
    let hosts = std::fs::read_to_string(std::path::Path::new(ck_core::hosts::HOSTS_FILE))
        .map_err(|e| ck_core::Error::io("read", ck_core::hosts::HOSTS_FILE, e))?;
    let status = match ck_core::hosts::status(&sites, &hosts) {
        ck_core::hosts::HostsStatus::Current => "current",
        ck_core::hosts::HostsStatus::NeedsSync => "needs_sync",
    };
    if json {
        return output::print_ok(output::SyncBody {
            status: status.to_owned(),
        });
    }
    let text = match status {
        "current" => "the hosts file holds the sites' current block",
        _ => "the hosts file needs a sync: run `ck hosts sync`",
    };
    output::print_line(text)
}

/// `ck hosts sync`: the explicit action that writes the block, elevating
/// only when a byte would change.
#[cfg(target_os = "linux")]
pub fn hosts_sync(paths: Paths, json: bool) -> Result<()> {
    match ck_core::hosts::sync(&paths, std::path::Path::new(ck_core::hosts::HOSTS_FILE))? {
        ck_core::hosts::SyncSummary::AlreadyCurrent => {
            if json {
                output::print_ok(output::SyncBody {
                    status: "current".to_owned(),
                })
            } else {
                output::print_line(
                    "the hosts file already holds the block; nothing was asked of the system",
                )
            }
        }
        ck_core::hosts::SyncSummary::Elevated => {
            if json {
                output::print_ok(output::SyncBody {
                    status: "synced".to_owned(),
                })
            } else {
                output::print_line("the hosts file holds the sites' block")
            }
        }
    }
}

/// `ck trust status`: every store that reads this profile's CA, each on its
/// own — the system store, every browser NSS database and the Firefox
/// profiles.
#[cfg(target_os = "linux")]
pub fn trust_status(paths: Paths, json: bool) -> Result<()> {
    let stores = ck_core::trust::status(&paths)?;
    if json {
        return output::print_ok(output::TrustBody {
            status: stores.overall().as_str(),
            stores: &stores,
        });
    }
    for line in output::trust_lines(&stores) {
        output::print_line(&line)?;
    }
    Ok(())
}

/// `ck trust sync`: install the profile's local CA into every store a
/// browser or tool reads — the user's own NSS database and Firefox
/// profiles without elevation, then the system store, elevating once.
#[cfg(target_os = "linux")]
pub fn trust_sync(paths: Paths, json: bool) -> Result<()> {
    let ca = paths.ca_cert_file();
    if !ca.exists() {
        return Err(ck_core::Error::Internal(format!(
            "{} does not exist yet; the local CA is created at the first \
             supervisor start, so start a service first",
            ca.display()
        )));
    }
    // The user's stores first: they need no elevation, so a canceled
    // polkit prompt still leaves the browsers trusting the CA. Each store
    // is best-effort: a failed one is reported, never a reason to skip the
    // system store.
    let synced = ck_core::trust::sync_user_stores(&paths, &ca);
    let exe = ck_core::hosts::program_path()?;
    let ca_text = ca.display().to_string();
    ck_core::hosts::launch_as(&exe, &["trust-apply", "--ca", &ca_text], "the trust sync")?;
    if json {
        return output::print_ok(output::TrustSyncBody {
            status: "synced",
            failed: &synced.failed,
        });
    }
    output::print_line(&format!(
        "the CA is trusted in the system store and in {} browser database(s) \
         ({} Firefox profile(s)); quit and reopen any browser that is open",
        synced.browser_databases, synced.firefox_profiles
    ))?;
    print_store_failures(&synced.failed)
}

/// One line per user store a sync or removal could not change.
#[cfg(target_os = "linux")]
fn print_store_failures(failed: &[ck_core::trust::StoreFailure]) -> Result<()> {
    for failure in failed {
        output::print_line(&format!(
            "not changed: {}: {}",
            failure.store, failure.reason
        ))?;
    }
    Ok(())
}

/// `ck trust remove`: take the profile's CA back out of every store.
#[cfg(target_os = "linux")]
pub fn trust_remove(paths: Paths, json: bool) -> Result<()> {
    let exe = ck_core::hosts::program_path()?;
    ck_core::hosts::launch_as(&exe, &["trust-remove"], "the trust removal")?;
    let removed = ck_core::trust::remove_user_stores(&paths);
    if json {
        return output::print_ok(output::TrustSyncBody {
            status: "removed",
            failed: &removed.failed,
        });
    }
    output::print_line("the profile's CA is out of the system store and the browser stores")?;
    print_store_failures(&removed.failed)
}

/// `ck install`: the compiled trust and catalog URL only. With no version,
/// Nginx, MySQL, PostgreSQL, Valkey, Mailpit, phpMyAdmin, Adminer and
/// Composer install the newest the catalog offers this computer; PHP and the
/// rest are refused in `ck_core::runtime`, which names the fix. Adminer is
/// refused while no PHP 8.0 or newer is installed, before the engine stops.
/// An install that fills an empty slot runs with the engine stopped and
/// puts it back; a version already present, a refused second one or a
/// tool (Composer) leaves the engine alone.
#[cfg(feature = "net")]
pub async fn install(
    paths: &Paths,
    transport: &dyn Transport,
    name: &str,
    version: Option<&str>,
    json: bool,
) -> Result<()> {
    let trust = Trust::release()?;
    let url = compiled_catalog_url()?;
    let service = RuntimeService::new(paths, &trust, transport, url)?;
    let work = || match version {
        Some(version) => Ok((
            version.to_owned(),
            service.install(name, version, SystemTime::now)?,
        )),
        None => {
            let (version, outcome) = service.install_newest(name, SystemTime::now)?;
            Ok((version.to_string(), outcome))
        }
    };
    runtime::check_install(paths, name)?;
    let stop = runtime::install_changes_slot(paths, name, version)?;
    let outcome = maintain(paths, stop, work).await?;
    report_change(outcome, json, |(version, outcome)| {
        let body = InstallBody::new(name, &version, &outcome);
        if json {
            return output::print_ok(body);
        }
        output::print_line(&output::install_line(&body))
    })
}

/// `ck update`: the compiled trust and catalog URL only. The engine stops,
/// the new version is installed and selected, and it is kept only when its
/// service starts on it; otherwise the old version comes back.
///
/// A tool takes no version: the newest the catalog offers is installed and
/// the older ones are removed (`RuntimeService::update_tool`), with the
/// engine left alone. A tool with lines (Node) takes the major and moves to
/// the newest patch of that major only.
#[cfg(feature = "net")]
pub async fn update(
    paths: &Paths,
    transport: &dyn Transport,
    name: &str,
    version: Option<&str>,
    json: bool,
) -> Result<()> {
    let tool = ck_core::runtime::is_tool(name);
    if tool && ck_core::version::major_lined(name) {
        let major = version.ok_or_else(|| {
            ck_core::Error::Internal(format!("name the major, as in `ck update {name} <major>`"))
        })?;
        let trust = Trust::release()?;
        let url = compiled_catalog_url()?;
        let service = RuntimeService::new(paths, &trust, transport, url)?;
        let (newest, _removed) = service.update_line(name, major, SystemTime::now)?;
        return print_runtime_change(name, newest.as_str(), "selected", json);
    }
    let version = match (tool, version) {
        (true, None) => None,
        (true, Some(_)) => {
            return Err(ck_core::Error::Internal(format!(
                "{name} updates to the newest version the catalog offers; run `ck update {name}` \
                 with no version"
            )));
        }
        (false, None) => {
            return Err(ck_core::Error::Internal(format!(
                "name the version, as in `ck update {name} <version>`"
            )));
        }
        (false, Some(_)) if !runtime::has_version_slots(name) => {
            return Err(ck_core::Error::Internal(
                "updates are available only for PHP, Node, Nginx, MySQL, PostgreSQL, Valkey, \
                 Mailpit, phpMyAdmin, Adminer and Composer on Linux and macOS"
                    .to_owned(),
            ));
        }
        (false, Some(version)) => Some(version),
    };
    let trust = Trust::release()?;
    let url = compiled_catalog_url()?;
    let service = RuntimeService::new(paths, &trust, transport, url)?;
    let Some(version) = version else {
        // A tool: no service runs it, so the engine is left alone.
        let (newest, _removed) = service.update_tool(name, SystemTime::now)?;
        return print_runtime_change(name, newest.as_str(), "selected", json);
    };
    let mut session = live(paths);
    let outcome = restart::update_in_place(
        &mut session,
        paths,
        &service,
        name,
        version,
        SystemTime::now,
    )
    .await?;
    report_change(outcome, json, |_| {
        print_runtime_change(name, version, "selected", json)
    })
}

/// `ck use`: selects an installed version with the engine stopped, then
/// puts it back.
#[cfg(feature = "net")]
pub async fn select(paths: &Paths, name: &str, version: &str, json: bool) -> Result<()> {
    let stop = runtime::has_version_slots(name);
    let outcome = maintain(paths, stop, || runtime::select(paths, name, version)).await?;
    report_change(outcome, json, |()| {
        print_runtime_change(name, version, "selected", json)
    })
}

/// `ck uninstall`: removes a version with the engine stopped, then puts
/// back what still exists.
#[cfg(feature = "net")]
pub async fn uninstall(paths: &Paths, name: &str, version: &str, json: bool) -> Result<()> {
    let stop = runtime::has_version_slots(name);
    let outcome = maintain(paths, stop, || runtime::uninstall(paths, name, version)).await?;
    report_change(outcome, json, |()| {
        print_runtime_change(name, version, "uninstalled", json)
    })
}

/// Whether `ck uninstall --all` may go ahead, decided before anything is
/// touched.
#[cfg(feature = "net")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    Go,
    /// Ask on the terminal first.
    Ask,
    /// Not on a terminal and no `--yes`: nothing is touched.
    Refuse,
}

/// `--yes` goes ahead; otherwise ask on a terminal and refuse elsewhere, so
/// a script never removes anything it did not say yes to.
#[cfg(feature = "net")]
pub fn confirmation(yes: bool, terminal: bool) -> Confirm {
    match (yes, terminal) {
        (true, _) => Confirm::Go,
        (false, true) => Confirm::Ask,
        (false, false) => Confirm::Refuse,
    }
}

/// `ck uninstall --all [--purge-data] [--yes]`: the user-level half of
/// taking CK Dev off this computer (`ck_core::uninstall::user_cleanup`).
/// Each step runs even when an earlier one failed; any step that did not
/// finish makes the command exit non-zero after the report.
#[cfg(feature = "net")]
pub async fn uninstall_all(paths: &Paths, purge: bool, yes: bool, json: bool) -> Result<()> {
    use std::io::IsTerminal as _;

    use ck_core::uninstall::{self, REMOVE_PACKAGE_COMMAND};

    if !uninstall::SUPPORTED {
        return Err(ck_core::Error::Internal(
            "`ck uninstall --all` is not supported on this OS yet (D26)".to_owned(),
        ));
    }
    match confirmation(yes, std::io::stdin().is_terminal()) {
        Confirm::Go => {}
        Confirm::Refuse => {
            return Err(ck_core::Error::Internal(
                "`ck uninstall --all` asks before it removes anything; pass --yes when it \
                 does not run on a terminal"
                    .to_owned(),
            ));
        }
        Confirm::Ask => {
            if !ask_to_uninstall(paths, purge)? {
                return Err(ck_core::Error::Internal(
                    "canceled; nothing was removed".to_owned(),
                ));
            }
        }
    }

    let done = uninstall::user_cleanup(paths, purge).await?;
    let unfinished = (!done.problems.is_empty()).then(|| {
        ck_core::Error::Internal(format!(
            "{} step(s) did not finish: {}",
            done.problems.len(),
            done.problems.join("; ")
        ))
    });
    if json {
        if let Some(error) = unfinished {
            return Err(error);
        }
        return output::print_ok(UninstallAllBody {
            engine_stopped: done.engine_stopped,
            autostart_removed: done.autostart_removed,
            launchers_removed: done.launchers_removed,
            data_removed: done.data_removed,
            next: REMOVE_PACKAGE_COMMAND,
        });
    }
    let data = paths.data.display();
    for line in [
        format!(
            "engine: {}",
            if done.engine_stopped {
                "stopped"
            } else {
                "not running"
            }
        ),
        format!(
            "start at login: {}",
            if done.autostart_removed {
                "removed"
            } else {
                "no entry"
            }
        ),
        format!(
            "terminal commands: {}",
            if done.launchers_removed {
                "removed"
            } else {
                "none of ours"
            }
        ),
        if done.data_removed {
            format!("data folder: removed {data}")
        } else {
            format!("data folder: kept {data}")
        },
    ] {
        output::print_line(&line)?;
    }
    for problem in &done.problems {
        output::print_line(&format!("not done: {problem}"))?;
    }
    output::print_line(&format!(
        "To finish, run: {REMOVE_PACKAGE_COMMAND} (it stops every user's engine and \
         removes the hosts lines and the system CA)"
    ))?;
    unfinished.map_or(Ok(()), Err)
}

/// Body of `ck uninstall --all --json`.
#[cfg(feature = "net")]
#[derive(serde::Serialize)]
struct UninstallAllBody {
    engine_stopped: bool,
    autostart_removed: bool,
    launchers_removed: bool,
    data_removed: bool,
    /// The command that finishes the removal.
    next: &'static str,
}

/// Asks on the terminal (the question on stderr, so `--json` output stays
/// one document); only `y` or `yes` goes ahead.
#[cfg(feature = "net")]
fn ask_to_uninstall(paths: &Paths, purge: bool) -> Result<bool> {
    use std::io::{BufRead as _, Write as _};

    let mut question = String::from(
        "This stops CK Dev's engine, removes its local CA from your browsers' stores, \
         start at login and its terminal commands.\n",
    );
    if purge {
        question.push_str(&format!(
            "It also deletes {}: every database and installed runtime. Your site \
             folders are not touched.\n",
            paths.data.display()
        ));
    }
    question.push_str("Continue? [y/N] ");
    let mut stderr = std::io::stderr().lock();
    stderr
        .write_all(question.as_bytes())
        .and_then(|()| stderr.flush())
        .map_err(|e| ck_core::Error::os("write to stderr", e))?;
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|e| ck_core::Error::os("read the answer", e))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Runs a runtime change, inside `restart::around` when it changes what
/// the engine runs (`stop`); a supervisor that was not running stays
/// stopped.
#[cfg(feature = "net")]
async fn maintain<T>(
    paths: &Paths,
    stop: bool,
    work: impl FnOnce() -> Result<T>,
) -> Result<Around<T>> {
    if stop {
        restart::around(&mut live(paths), false, work).await
    } else {
        Ok(Around {
            work: work(),
            restart: Ok(None),
        })
    }
}

/// Reports a runtime change and the engine after it.
///
/// - The change failed: its error, with the engine's trouble appended.
/// - The change worked and the engine is back: `print`'s output, exit 0.
/// - The change worked but the engine is not fully back: the text output
///   prints the change, one `<service>: <reason>` line per service that
///   did not come back, then the error; `--json` prints only the error.
///   The exit code is the engine error's (6 when a service did not come
///   back).
#[cfg(feature = "net")]
fn report_change<T>(
    outcome: Around<T>,
    json: bool,
    print: impl FnOnce(T) -> Result<()>,
) -> Result<()> {
    let Around { work, restart } = outcome;
    let value = match work {
        Ok(value) => value,
        Err(error) => return Err(restart::with_restart_problem(error, &restart)),
    };
    let (problem, failed) = match restart {
        Ok(Some(report)) => (report.problem(), report.failed),
        Ok(None) => (None, Vec::new()),
        Err(error) => (Some(error), Vec::new()),
    };
    if json && let Some(problem) = problem {
        return Err(problem);
    }
    print(value)?;
    for failure in &failed {
        output::print_line(&format!("{}: {}", failure.service, failure.reason))?;
    }
    problem.map_or(Ok(()), Err)
}

#[cfg(feature = "net")]
fn compiled_catalog_url() -> Result<&'static str> {
    CATALOG_URL.ok_or_else(|| {
        ck_core::Error::Internal("no catalog URL is compiled into this build".to_owned())
    })
}

/// Reports a completed selection or removal.
#[cfg(feature = "net")]
fn print_runtime_change(name: &str, version: &str, outcome: &str, json: bool) -> Result<()> {
    if json {
        return output::print_ok(output::RuntimeChangeBody {
            name,
            version,
            outcome,
        });
    }
    output::print_line(&format!("{name} {version}: {outcome}"))
}

/// `ck installed [--json]`. Reads the install layout only: no catalog, no
/// network and no trust check.
#[cfg(feature = "net")]
pub fn installed(paths: &Paths, json: bool) -> Result<()> {
    layout::ensure(paths)?;
    let found = runtime::installed_with_selection(paths)?;
    let body = InstalledBody {
        runtimes: found
            .into_iter()
            .map(|(runtime, selected)| RuntimeBody::new(&runtime, selected))
            .collect(),
    };
    if json {
        return output::print_ok(body);
    }
    output::print_line(&output::installed_lines(&body))
}
