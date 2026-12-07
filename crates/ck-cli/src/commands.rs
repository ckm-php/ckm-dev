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

use crate::output::{self, PathsBody, ServiceBody, StatusBody, SupervisorBody, SupervisorStopBody};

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

/// The result of `start` or `stop`: the service's state after it.
fn print_service(service: ServiceStatus, json: bool) -> Result<()> {
    if json {
        output::print_ok(ServiceBody { service })
    } else {
        output::print_line(&output::service_line(&service))
    }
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
/// read the profile's CA once, prove those bytes carry CK Dev's
/// `.test`-only profile, then install exactly them into the system's local
/// certificate folder. One read, one install: nothing can change under
/// the path between the two, and nothing here elevates — the sync that
/// launched this did.
#[cfg(all(target_os = "linux", feature = "certs"))]
pub fn trust_apply(ca: &std::path::Path) -> Result<()> {
    let bytes = std::fs::read(ca).map_err(|e| ck_core::Error::io("read", ca, e))?;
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
/// this did — and the helper only reads the two files it is given and
/// writes the one hosts file, exactly as its tests describe.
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

/// `ck site list [--json]`. Every site with its domain, line and web root.
pub fn site_list(paths: Paths, json: bool) -> Result<()> {
    let sites = ck_core::site::load(&paths)?;
    let found: Vec<output::SiteBody> = sites
        .iter()
        .map(|site| output::SiteBody {
            slug: site.slug.clone(),
            domain: site.domain(),
            root: site.root.display().to_string(),
            php_line: site.php_line.clone(),
            php_installed: ck_core::site::line_installed(&paths, &site.php_line),
            front_controller: site.front_controller,
        })
        .collect();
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
            let fallback = if site.front_controller {
                "  front-controller"
            } else {
                ""
            };
            format!("{}  {}  {}{}", site.domain, line, site.root, fallback)
        })
        .collect();
    output::print_line(&lines.join("\n"))
}

/// `ck site add`: add one site, `--php` defaulting to the newest installed
/// line. The site is served at the next supervisor start.
pub fn site_add(
    paths: Paths,
    slug: &str,
    root: &std::path::Path,
    php_line: Option<&str>,
    front_controller: bool,
    json: bool,
) -> Result<()> {
    let line = match php_line {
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
            slug: slug.to_owned(),
            root: root.to_path_buf(),
            php_line: line.clone(),
            front_controller,
        },
    )?;
    if json {
        return output::print_ok(output::SiteBody {
            slug: site.slug.clone(),
            domain: site.domain(),
            root: site.root.display().to_string(),
            php_line: site.php_line.clone(),
            php_installed: ck_core::site::line_installed(&paths, &site.php_line),
            front_controller: site.front_controller,
        });
    }
    output::print_line(&format!(
        "{} added on php {}; it serves at the next supervisor start \
         (ck supervisor stop, then ck start) and its hosts line lands with \
         `ck hosts sync`",
        site.domain(),
        site.php_line
    ))
}

/// `ck site line`: change a site's PHP line, served at the next
/// supervisor start.
pub fn site_line(paths: Paths, slug: &str, line: &str, json: bool) -> Result<()> {
    let site = ck_core::site::set_line(&paths, slug, line)?;
    if json {
        return output::print_ok(output::SiteBody {
            slug: site.slug.clone(),
            domain: site.domain(),
            root: site.root.display().to_string(),
            php_line: site.php_line.clone(),
            php_installed: ck_core::site::line_installed(&paths, &site.php_line),
            front_controller: site.front_controller,
        });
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

/// `ck trust status`: whether the system store holds this profile's CA.
#[cfg(target_os = "linux")]
pub fn trust_status(paths: Paths, json: bool) -> Result<()> {
    let status = match ck_core::trust::status(&paths) {
        ck_core::trust::TrustStatus::Current => "current",
        ck_core::trust::TrustStatus::NeedsSync => "needs_sync",
        ck_core::trust::TrustStatus::NotInstalled => "not_installed",
    };
    if json {
        return output::print_ok(output::SyncBody {
            status: status.to_owned(),
        });
    }
    let text = match status {
        "current" => "the system store holds this profile's CA",
        "not_installed" => {
            "the system store does not hold this profile's CA yet; run `ck trust sync`"
        }
        _ => "the installed CA is not this profile's; run `ck trust sync` to replace it",
    };
    output::print_line(text)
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
    // polkit prompt still leaves the browsers trusting the CA.
    let (nss, firefox) = ck_core::trust::sync_user_stores(&paths.home, &ca)?;
    let exe = ck_core::hosts::program_path()?;
    let ca_text = ca.display().to_string();
    ck_core::hosts::launch_as(&exe, &["trust-apply", "--ca", &ca_text], "the trust sync")?;
    if json {
        output::print_ok(output::SyncBody {
            status: "synced".to_owned(),
        })
    } else {
        let nss = if nss { "browsers and tools" } else { "tools" };
        output::print_line(&format!(
            "the CA is trusted in the system store and in {nss} ({firefox} Firefox profile(s)); \
             quit and reopen any browser that is open"
        ))
    }
}

/// `ck trust remove`: take the profile's CA back out of every store.
#[cfg(target_os = "linux")]
pub fn trust_remove(paths: Paths, json: bool) -> Result<()> {
    let exe = ck_core::hosts::program_path()?;
    ck_core::hosts::launch_as(&exe, &["trust-remove"], "the trust removal")?;
    ck_core::trust::remove_user_stores(&paths.home)?;
    if json {
        output::print_ok(output::SyncBody {
            status: "removed".to_owned(),
        })
    } else {
        output::print_line("the profile's CA is out of the system store and the browser stores")
    }
}

/// `ck install` and `ck update` use only the compiled trust and catalog URL.
#[cfg(feature = "net")]
pub fn install(
    paths: &Paths,
    transport: &dyn Transport,
    name: &str,
    version: &str,
    json: bool,
    update: bool,
) -> Result<()> {
    let trust = Trust::release()?;
    let url = CATALOG_URL.ok_or_else(|| {
        ck_core::Error::Internal("no catalog URL is compiled into this build".to_owned())
    })?;
    let service = RuntimeService::new(paths, &trust, transport, url)?;
    if update {
        service.update(name, version, SystemTime::now)?;
        return print_runtime_change(name, version, "selected", json);
    }
    let outcome = service.install(name, version, SystemTime::now)?;
    let body = InstallBody::new(name, version, &outcome);
    if json {
        return output::print_ok(body);
    }
    output::print_line(&output::install_line(&body))
}

/// Reports a completed selection or removal.
#[cfg(feature = "net")]
pub fn print_runtime_change(name: &str, version: &str, outcome: &str, json: bool) -> Result<()> {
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
