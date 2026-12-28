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

use ck_core::php_settings::{self, PhpCheckTarget, PhpSettings};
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

/// `ck php …` answers on Linux only this round, as the window's PHP
/// settings do: PHP-FPM is built and tested there (D26).
fn php_supported() -> Result<()> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err(ck_core::Error::Internal(
            "PHP's settings are Linux only this round (D26)".to_owned(),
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

/// The root-side half of `ck trust sync` (hidden, Linux this round, D26):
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

/// The root-side half of `ck trust remove` (hidden, Linux this round):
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

/// The root-side half of `ck hosts sync` (hidden, Linux this round, D26):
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
        front_controller: site.front_controller,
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
            let fallback = if site.front_controller {
                "  front-controller"
            } else {
                ""
            };
            let https = if site.https { "" } else { "  http only" };
            let problem = site
                .folder_problem
                .as_ref()
                .map(|reason| format!("  not served (503): {reason}"))
                .unwrap_or_default();
            format!(
                "{}  {}  {}{}{}{}{}",
                site.domain, line, site.root, web_dir, fallback, https, problem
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
    pub front_controller: bool,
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
            front_controller: new.front_controller,
            web_dir: new.web_dir,
            https: new.https,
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

/// `ck site remove`: take a site out of the list; its config and hosts
/// line disappear at the next supervisor start and sync.
pub fn site_remove(paths: Paths, slug: &str, json: bool) -> Result<()> {
    ck_core::site::remove(&paths, slug)?;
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
/// Nginx, MySQL, Valkey, Mailpit, phpMyAdmin and Composer install the newest
/// the catalog offers this computer; PHP and the rest are refused in
/// `ck_core::runtime`, which names the fix.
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
/// engine left alone.
#[cfg(feature = "net")]
pub async fn update(
    paths: &Paths,
    transport: &dyn Transport,
    name: &str,
    version: Option<&str>,
    json: bool,
) -> Result<()> {
    let tool = ck_core::runtime::is_tool(name);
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
                "updates are available only for PHP, Nginx, MySQL, Valkey, Mailpit, phpMyAdmin \
                 and Composer on Linux and macOS"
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
            "`ck uninstall --all` is Linux only this round".to_owned(),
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
            shims_removed: done.shims_removed,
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
            "php and composer commands: {}",
            if done.shims_removed {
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
    shims_removed: bool,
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
         start at login and its php and composer commands.\n",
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

/// `ck composer [args…]`: Composer on the current folder's PHP line
/// (`ck_core::composer::command`). On Unix this process becomes PHP, so
/// Composer owns the terminal, its signals and its exit code; returning at
/// all means the program could not be started.
pub fn composer(paths: &Paths, args: &[std::ffi::OsString]) -> Result<()> {
    let cwd = current_dir()?;
    let command = ck_core::composer::command(paths, &cwd, args)?;
    exec_program(&command.program, &command.args, &[], None, "run Composer")
}

/// `ck exec php [args…]`: PHP on the current folder's line, as `ck
/// composer` picks it (`ck_core::composer::php_command`); this process
/// becomes PHP.
pub fn exec_php(paths: &Paths, args: &[std::ffi::OsString]) -> Result<()> {
    let cwd = current_dir()?;
    let command = ck_core::composer::php_command(paths, &cwd, args)?;
    exec_program(
        &command.program,
        &command.args,
        &command.env,
        None,
        "run PHP",
    )
}

fn current_dir() -> Result<std::path::PathBuf> {
    std::env::current_dir().map_err(|e| ck_core::Error::os("read the current folder", e))
}

/// Replaces this process with `program`, in `dir` when given, with `env`
/// added to the caller's environment. Returning at all is a failure.
#[cfg(unix)]
fn exec_program(
    program: &std::path::Path,
    args: &[std::ffi::OsString],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    dir: Option<&std::path::Path>,
    what: &'static str,
) -> Result<()> {
    use std::os::unix::process::CommandExt as _;

    let mut command = std::process::Command::new(program);
    command.args(args).envs(env.iter().cloned());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    Err(ck_core::Error::os(what, command.exec()))
}

/// The core refuses these commands off Unix; this only keeps a program
/// from ever being started there.
#[cfg(not(unix))]
fn exec_program(
    program: &std::path::Path,
    args: &[std::ffi::OsString],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    dir: Option<&std::path::Path>,
    what: &'static str,
) -> Result<()> {
    let _ = (program, args, env, dir);
    Err(ck_core::Error::Internal(format!(
        "{what}: not supported on this OS yet"
    )))
}

/// `ck site shell <slug>` (Linux): this process becomes the user's shell
/// (`$SHELL` when it is an absolute, executable path, else `/bin/sh`) in
/// the site directory, with the session shims folder first on the PATH (see
/// [`shell_path`]). Nothing outside the data folder changes.
pub fn site_shell(paths: &Paths, slug: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let site = ck_core::site::load(paths)?
            .into_iter()
            .find(|site| site.slug == slug)
            .ok_or_else(|| ck_core::Error::InvalidSite {
                slug: ck_core::error::escape_untrusted(slug),
                reason: "is not in the site list".to_owned(),
            })?;
        if !site.root.is_dir() {
            return Err(ck_core::Error::Internal(format!(
                "the site folder {} does not exist",
                site.root.display()
            )));
        }
        let shims = ck_core::shims::session_dir(paths)?;
        let path = shell_path(&shims, std::env::var_os("PATH").as_deref())?;
        exec_program(
            &user_shell(std::env::var_os("SHELL").as_deref()),
            &[],
            &[(std::ffi::OsString::from("PATH"), path)],
            Some(&site.root),
            "start your shell",
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (paths, slug);
        Err(ck_core::Error::Internal(
            "`ck site shell` is not supported on this OS yet".to_owned(),
        ))
    }
}

/// The folders a shell gets when the caller's PATH names none.
#[cfg(target_os = "linux")]
const DEFAULT_PATH: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

/// `shims` first, then every absolute entry of `current` except `shims`
/// itself, so a shell started inside another one does not list it twice.
/// Relative and empty entries name the current folder, here the site's, and
/// are dropped. With none left, [`DEFAULT_PATH`] follows.
#[cfg(target_os = "linux")]
fn shell_path(
    shims: &std::path::Path,
    current: Option<&std::ffi::OsStr>,
) -> Result<std::ffi::OsString> {
    let mut rest: Vec<std::path::PathBuf> = current
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|entry| entry.is_absolute() && entry != shims)
        .collect();
    if rest.is_empty() {
        rest.extend(DEFAULT_PATH.iter().map(std::path::PathBuf::from));
    }
    let mut entries = vec![shims.to_path_buf()];
    entries.append(&mut rest);
    std::env::join_paths(entries).map_err(|e| {
        ck_core::Error::Internal(format!("{} cannot go on PATH: {e}", shims.display()))
    })
}

/// `$SHELL` when it names an absolute, executable file, else `/bin/sh`.
#[cfg(target_os = "linux")]
fn user_shell(shell: Option<&std::ffi::OsStr>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    shell
        .map(std::path::PathBuf::from)
        .filter(|shell| {
            shell.is_absolute()
                && std::fs::metadata(shell)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .unwrap_or_else(|| std::path::PathBuf::from("/bin/sh"))
}

/// What `ck shims` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimsAction {
    Status,
    On,
    Off,
}

/// `ck shims status|on|off [--json]` (Linux): the `php` and `composer`
/// commands in `~/.local/bin`. Never edits a shell profile or PATH.
pub fn shims(paths: &Paths, action: ShimsAction, json: bool) -> Result<()> {
    use ck_core::shims::{self, ShimState};

    let status = match action {
        ShimsAction::Status => shims::status(paths)?,
        ShimsAction::On => shims::enable(paths)?,
        ShimsAction::Off => shims::disable(paths)?,
    };
    if json {
        return output::print_ok(status);
    }
    let dir = status.dir.display();
    let mut lines = vec![if status.dir_on_path {
        format!("folder: {dir} (on PATH)")
    } else {
        format!("folder: {dir} (not on PATH: log out and back in, or add it to PATH yourself)")
    }];
    lines.push(match &status.first_php {
        Some(php) => format!("first php on PATH: {}", php.display()),
        None => "first php on PATH: none".to_owned(),
    });
    for shim in &status.tools {
        let state = match shim.state {
            ShimState::Missing => "missing".to_owned(),
            ShimState::Ours => "ours".to_owned(),
            ShimState::Foreign => format!(
                "left alone (not written by {})",
                ck_core::branding::DISPLAY_NAME
            ),
        };
        lines.push(format!("{}: {state}", shim.tool));
    }
    output::print_line(&lines.join("\n"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::shell_path;

    /// The shims go first and once; entries that would name the site folder
    /// are dropped, and a PATH with nothing left gets the system's folders.
    #[test]
    fn the_shell_path_is_the_shims_then_absolute_folders() {
        let path = |current: Option<&str>| {
            shell_path(Path::new("/data/shims"), current.map(OsStr::new))
                .unwrap()
                .into_string()
                .unwrap()
        };
        assert_eq!(
            path(Some(":/usr/bin:.:/data/shims:vendor/bin:/opt/bin:")),
            "/data/shims:/usr/bin:/opt/bin"
        );
        for current in [None, Some(""), Some(".:bin"), Some("/data/shims")] {
            assert_eq!(
                path(current),
                "/data/shims:/usr/local/bin:/usr/bin:/bin",
                "{current:?}"
            );
        }
    }
}
