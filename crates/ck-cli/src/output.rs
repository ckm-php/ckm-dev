//! The `--json` documents, the text output, and how errors are printed.
//!
//! Every document is one line of JSON on stdout: `{"schema":1,"ok":true,…}`
//! with the body's fields beside `schema` and `ok`, or
//! `{"schema":1,"ok":false,"error":{"code":…,"message":…}}`. Without `--json`,
//! errors go to stderr as `ck: <message>`.

use std::io::{self, Write as _};
use std::path::PathBuf;

use ck_core::branding;
#[cfg(feature = "net")]
use ck_core::install::{InstallOutcome, InstalledRuntime};
use ck_core::ipc::protocol::ServiceStatus;
use ck_core::paths::{BuildKind, Profile};
use ck_core::php_settings::{ExtensionClass, ExtensionInfo, PhpSettings};
use ck_core::service::{RestartReport, ServiceState};
#[cfg(target_os = "linux")]
use ck_core::trust::{StoreFailure, StoreStatus, TrustStores};
use ck_core::{Error, ErrorBody, Result};
use serde::Serialize;

/// The version of every `--json` document.
pub const SCHEMA: u32 = 1;

/// A table cell for a value a service does not have, such as the pid of a
/// stopped service.
const EMPTY_CELL: &str = "-";

/// One `--json` document.
#[derive(Serialize)]
pub struct Document<T> {
    pub schema: u32,
    pub ok: bool,
    #[serde(flatten)]
    pub body: T,
}

/// Body of a failure: `"error": {"code", "message"}`.
#[derive(Serialize)]
pub struct Failure {
    pub error: ErrorBody,
}

/// Body of `ck paths --json`.
#[derive(Serialize)]
pub struct PathsBody {
    pub build: BuildKind,
    pub profile: Profile,
    pub home: PathBuf,
    pub data: PathBuf,
    /// `null` until the data folder exists, because the endpoint comes from
    /// its canonical path.
    pub endpoint: Option<String>,
}

/// Body of `ck status --json`.
#[derive(Serialize)]
pub struct StatusBody {
    /// `null` when no supervisor is running; `services` is then empty.
    pub supervisor: Option<SupervisorBody>,
    pub services: Vec<ServiceStatus>,
}

/// The running supervisor, from its `hello` reply.
#[derive(Serialize)]
pub struct SupervisorBody {
    pub pid: u32,
    pub version: String,
}

/// Body of `ck start --json` and `ck stop --json`.
#[derive(Serialize)]
pub struct ServiceBody {
    pub service: ServiceStatus,
}

/// Body of `ck supervisor stop --json`.
#[derive(Serialize)]
pub struct SupervisorStopBody {
    /// False when no supervisor was running.
    pub was_running: bool,
}

/// One service that did not come back after `ck apply`.
#[derive(Serialize)]
pub struct FailedBody {
    pub service: String,
    pub reason: String,
}

/// Body of `ck apply --json`.
#[derive(Serialize)]
pub struct ApplyBody {
    pub supervisor_was_running: bool,
    pub restarted: Vec<String>,
    pub failed: Vec<FailedBody>,
    pub services: Vec<ServiceStatus>,
}

impl ApplyBody {
    pub fn new(report: &RestartReport) -> Self {
        Self {
            supervisor_was_running: report.supervisor_was_running,
            restarted: report.restarted.clone(),
            failed: report
                .failed
                .iter()
                .map(|failure| FailedBody {
                    service: failure.service.clone(),
                    reason: failure.reason.clone(),
                })
                .collect(),
            services: report.services.clone(),
        }
    }
}

/// Body of `ck install --json`.
#[cfg(feature = "net")]
#[derive(Serialize)]
pub struct InstallBody {
    pub name: String,
    pub version: String,
    pub outcome: &'static str,
    /// A lossy string, so an unusual path cannot fail serialization after the
    /// install has already succeeded.
    pub path: String,
}

#[cfg(feature = "net")]
impl InstallBody {
    /// The command's validated names and the install result.
    pub fn new(name: &str, version: &str, outcome: &InstallOutcome) -> Self {
        let (outcome, path) = match outcome {
            InstallOutcome::Installed(path) => ("installed", path),
            InstallOutcome::AlreadyPresent(path) => ("already-present", path),
        };
        Self {
            name: name.to_owned(),
            version: version.to_owned(),
            outcome,
            path: path.to_string_lossy().into_owned(),
        }
    }
}

/// Body of `ck update`, `ck use` or `ck uninstall` with `--json`.
#[cfg(feature = "net")]
#[derive(Serialize)]
pub struct RuntimeChangeBody<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub outcome: &'a str,
}

/// One installed runtime in `ck installed --json`.
#[cfg(feature = "net")]
#[derive(Serialize)]
pub struct RuntimeBody {
    pub name: String,
    pub version: String,
    pub selected: bool,
}

#[cfg(feature = "net")]
impl RuntimeBody {
    pub fn new(runtime: &InstalledRuntime, selected: bool) -> Self {
        Self {
            name: runtime.name.to_string(),
            version: runtime.version.to_string(),
            selected,
        }
    }
}

/// Body of `ck installed --json`.
#[cfg(feature = "net")]
#[derive(Serialize)]
pub struct InstalledBody {
    pub runtimes: Vec<RuntimeBody>,
}

/// Body of `ck php set` and `ck php ext enable|disable --json`: the
/// line's settings as they are now kept.
#[derive(Serialize)]
pub struct PhpSettingsBody {
    pub line: String,
    pub settings: PhpSettings,
}

/// Body of `ck php ext list --json`.
#[derive(Serialize)]
pub struct PhpExtensionsBody {
    pub line: String,
    pub extensions: Vec<ExtensionInfo>,
}

/// One site as `ck site list` reports it.
#[derive(Serialize)]
pub struct SiteBody {
    pub slug: String,
    pub domain: String,
    /// The site directory.
    pub root: String,
    /// The running directory inside it, empty for the site directory
    /// itself.
    pub web_dir: String,
    pub php_line: String,
    pub php_installed: bool,
    /// The Node major the terminal commands use in its folder; absent when
    /// none is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Its start-up command, without the script; absent when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<StartupBody>,
    /// The URL rewrite preset's id, `custom` for the user's own rules.
    pub rewrite: &'static str,
    /// Whether the site answers over HTTPS too.
    pub https: bool,
    /// Why the site answers 503 instead of being served, naming the folder
    /// rule it breaks; absent when it is served.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_problem: Option<String>,
}

/// A site's start-up command as the site commands report it: the service
/// `ck start`, `stop` and `status` name, and its port when it has one.
#[derive(Serialize)]
pub struct StartupBody {
    pub service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Body of `ck site list --json`.
#[derive(Serialize)]
pub struct SitesBody {
    pub sites: Vec<SiteBody>,
}

/// One sync status, as `ck hosts status` and the remove commands report it.
#[derive(Serialize)]
pub struct SyncBody {
    /// `current`, `needs_sync`, `synced`, `not_installed` or `removed`.
    pub status: String,
}

/// Body of `ck trust status --json`: the one-word summary plus every store
/// on its own, because "the system store is current" is not the same answer
/// as "your browsers trust it".
#[cfg(target_os = "linux")]
#[derive(Serialize)]
pub struct TrustBody<'a> {
    /// `current`, `needs_sync`, `not_installed` or `unknown`.
    pub status: &'static str,
    #[serde(flatten)]
    pub stores: &'a TrustStores,
}

/// Body of `ck trust sync --json` and `ck trust remove --json`: the result,
/// and each user store that could not be changed (every store is
/// best-effort, so the others and the system store still were).
#[cfg(target_os = "linux")]
#[derive(Serialize)]
pub struct TrustSyncBody<'a> {
    /// `synced` or `removed`.
    pub status: &'static str,
    pub failed: &'a [StoreFailure],
}

/// The `ck trust status` text lines, one store each.
#[cfg(target_os = "linux")]
pub fn trust_lines(stores: &TrustStores) -> Vec<String> {
    let mut lines = vec![format!("system store: {}", trust_word(stores.system))];
    for store in &stores.nss {
        lines.push(format!("{}: {}", store.label, trust_word(store.status)));
    }
    if stores.firefox_profiles.profiles == 0 {
        lines.push("Firefox: no profile uses it here".to_owned());
    } else {
        lines.push(format!(
            "Firefox: {} of {} profile(s) trust the CA",
            stores.firefox_profiles.trusted, stores.firefox_profiles.profiles
        ));
    }
    lines
}

/// The text word for one store's verdict.
#[cfg(target_os = "linux")]
const fn trust_word(status: StoreStatus) -> &'static str {
    match status {
        StoreStatus::Current => "current",
        StoreStatus::NeedsSync => "needs sync",
        StoreStatus::NotInstalled => "not installed",
        StoreStatus::Unknown => "unknown",
    }
}

/// Prints `body` as a successful JSON document on stdout.
pub fn print_ok<T: Serialize>(body: T) -> Result<()> {
    let document = Document {
        schema: SCHEMA,
        ok: true,
        body,
    };
    let text = serde_json::to_string(&document)
        .map_err(|e| Error::Internal(format!("cannot write the JSON output: {e}")))?;
    print_line(&text)
}

/// Writes `text` and a newline to stdout. A closed pipe gives an error rather
/// than the panic that `println!` would give.
pub fn print_line(text: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{text}")
        .and_then(|()| stdout.flush())
        .map_err(|e| Error::os("write to stdout", e))
}

/// Prints `error` as a JSON document on stdout, or as `ck: <message>` on
/// stderr. When stdout cannot take the document, the message goes to stderr.
pub fn print_error(error: &Error, json: bool) {
    if json {
        let document = Document {
            schema: SCHEMA,
            ok: false,
            body: Failure {
                error: ErrorBody::from(error),
            },
        };
        if let Ok(text) = serde_json::to_string(&document)
            && print_line(&text).is_ok()
        {
            return;
        }
    }
    // Nothing is left to report a failure to, so it is ignored.
    let _ = writeln!(io::stderr().lock(), "{}: {error}", branding::COMMAND);
}

/// Prints a warning about a command that otherwise succeeded on stderr, as
/// `ck: warning: <text>`, so a `--json` document on stdout stays one line.
pub fn print_warning(text: &str) {
    // A warning that cannot be written has nowhere else to go.
    let _ = writeln!(
        io::stderr().lock(),
        "{}: warning: {text}",
        branding::COMMAND
    );
}

/// The name `--json` uses for a build kind.
pub const fn build_name(build: BuildKind) -> &'static str {
    match build {
        BuildKind::Debug => "debug",
        BuildKind::Release => "release",
    }
}

/// The name `--json` uses for a profile.
pub const fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Standard => "standard",
        Profile::Isolated => "isolated",
    }
}

/// The name `--json` uses for a service state.
pub const fn state_name(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Stopped => "stopped",
        ServiceState::Starting => "starting",
        ServiceState::Running => "running",
        ServiceState::Stopping => "stopping",
        ServiceState::Failed => "failed",
    }
}

/// A service's state as the text output shows it: its state name, or what
/// restart on crash (D39) makes of it. A `failed` service whose restart
/// waits is `restarting`, one that was restarted and failed again without
/// one waiting is `crashed`, and a service restarted since the user last
/// started it says how often, as `running (restarted 2 times)`.
pub fn state_text(service: &ServiceStatus) -> String {
    let state = state_name(service.state);
    match (
        service.state,
        service.restart_at.is_some(),
        service.restarts,
    ) {
        (ServiceState::Failed, true, _) => "restarting".to_owned(),
        (ServiceState::Failed, false, 1..) => "crashed".to_owned(),
        (_, _, 0) => state.to_owned(),
        (_, _, 1) => format!("{state} (restarted once)"),
        (_, _, n) => format!("{state} (restarted {n} times)"),
    }
}

/// One service after `ck start` or `ck stop`, such as
/// `mysql: running (pid 4242, port 13306)` or `php-8-5: stopped (port 19085)`.
pub fn service_line(service: &ServiceStatus) -> String {
    let state = state_text(service);
    let port = port_text(service.port);
    match service.pid {
        Some(pid) => format!("{}: {state} (pid {pid}, {port})", service.id),
        None => format!("{}: {state} ({port})", service.id),
    }
}

/// `port 13306`, or `no port` for a service that declares none (0).
fn port_text(port: u16) -> String {
    if port == 0 {
        "no port".to_owned()
    } else {
        format!("port {port}")
    }
}

/// The first text line `ck apply` prints.
pub fn apply_headline(report: &RestartReport) -> String {
    if !report.supervisor_was_running {
        return "Supervisor: started".to_owned();
    }
    if report.restarted.is_empty() {
        return "Supervisor: restarted; nothing was running".to_owned();
    }
    // A service that did not come back is not "back": its own line names it.
    let back: Vec<&str> = report
        .restarted
        .iter()
        .filter(|service| {
            !report
                .failed
                .iter()
                .any(|failure| &failure.service == *service)
        })
        .map(String::as_str)
        .collect();
    if back.is_empty() {
        "Supervisor: restarted; nothing came back".to_owned()
    } else {
        format!("Supervisor: restarted; back: {}", back.join(", "))
    }
}

/// The one text line `ck install` prints.
#[cfg(feature = "net")]
pub fn install_line(body: &InstallBody) -> String {
    format!(
        "{} {}: {} at {}",
        body.name, body.version, body.outcome, body.path
    )
}

/// The text `ck installed` prints: one `name version` line each, or a note
/// when nothing is installed.
#[cfg(feature = "net")]
pub fn installed_lines(body: &InstalledBody) -> String {
    if body.runtimes.is_empty() {
        return "No runtimes installed.".to_owned();
    }
    body.runtimes
        .iter()
        .map(|runtime| {
            let selected = if runtime.selected { " (selected)" } else { "" };
            format!("{} {}{selected}", runtime.name, runtime.version)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `ck status` table: a header row, then one row per service. Columns
/// are left-aligned and two spaces apart, and no line ends in spaces.
pub fn status_table(services: &[ServiceStatus]) -> String {
    let header = ["SERVICE", "STATE", "PID", "PORT", "SINCE"].map(String::from);
    let rows: Vec<[String; 5]> = std::iter::once(header)
        .chain(services.iter().map(|service| {
            [
                service.id.to_string(),
                state_text(service),
                service
                    .pid
                    .map_or_else(|| EMPTY_CELL.to_owned(), |pid| pid.to_string()),
                if service.port == 0 {
                    EMPTY_CELL.to_owned()
                } else {
                    service.port.to_string()
                },
                service
                    .since
                    .clone()
                    .unwrap_or_else(|| EMPTY_CELL.to_owned()),
            ]
        }))
        .collect();
    table(&rows)
}

/// The text `ck php ext list` prints: a header row, then one
/// `NAME CLASS STATE` row per extension of the line's build.
pub fn extension_table(extensions: &[ExtensionInfo]) -> String {
    let header = ["EXTENSION", "CLASS", "STATE"].map(String::from);
    let rows: Vec<[String; 3]> = std::iter::once(header)
        .chain(extensions.iter().map(|extension| {
            let class = match extension.class {
                ExtensionClass::Builtin => "built-in",
                ExtensionClass::Default => "default",
                ExtensionClass::Optional => "optional",
            };
            let state = if extension.enabled { "on" } else { "off" };
            [extension.name.clone(), class.to_owned(), state.to_owned()]
        }))
        .collect();
    table(&rows)
}

/// Rows as columns, left-aligned and two spaces apart; no line ends in
/// spaces.
fn table<const N: usize>(rows: &[[String; N]]) -> String {
    // `format!` pads by `char`, so widths are counted the same way.
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = cell.chars().count().max(*width);
        }
    }

    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            cells.join("  ").trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(all(test, feature = "net"))]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn install_and_installed_bodies_are_one_json_document() {
        let path = PathBuf::from("runtimes/php/8.5.13-ck1");
        let install = InstallBody::new(
            "php",
            "8.5.13-ck1",
            &InstallOutcome::Installed(path.clone()),
        );
        let document = Document {
            schema: SCHEMA,
            ok: true,
            body: &install,
        };
        let text = serde_json::to_string(&document).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["schema"], 1);
        assert_eq!(value["ok"], true);
        assert_eq!(value["name"], "php");
        assert_eq!(value["version"], "8.5.13-ck1");
        assert_eq!(value["outcome"], "installed");
        assert_eq!(value["path"], path.to_str().unwrap());
        assert_eq!(
            install_line(&install),
            format!("php 8.5.13-ck1: installed at {}", path.display())
        );

        let installed = InstalledBody {
            runtimes: vec![RuntimeBody {
                name: "php".to_owned(),
                version: "8.5.13-ck1".to_owned(),
                selected: true,
            }],
        };
        let document = Document {
            schema: SCHEMA,
            ok: true,
            body: &installed,
        };
        let text = serde_json::to_string(&document).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["runtimes"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["runtimes"][0]["selected"], true);
        assert_eq!(installed_lines(&installed), "php 8.5.13-ck1 (selected)");
    }
}

/// The text `ck status`, `ck start` and `ck stop` print for the real
/// services (M3a). These tests need no `net` feature, so they also run in
/// the cross-target clippy configurations.
#[cfg(test)]
mod status_tests {
    use ck_core::ports;
    use ck_core::service::ServiceId;
    #[cfg(target_os = "linux")]
    use ck_core::trust::{BrowserStore, FirefoxStores, StoreStatus, TrustStores};

    use super::*;

    /// One service as the supervisor reports it, with the fields the text
    /// output reads; the rest never reaches a line or a cell.
    fn service(
        id: &str,
        state: ServiceState,
        pid: Option<u32>,
        port: u16,
        since: Option<&str>,
    ) -> ServiceStatus {
        ServiceStatus {
            id: ServiceId::new(id).unwrap(),
            state,
            pid,
            port,
            since: since.map(str::to_owned),
            adopted: false,
            protected: false,
            last_error: None,
            restarts: 0,
            restart_at: None,
        }
    }

    #[test]
    fn restart_on_crash_reads_as_restarting_crashed_or_restarted() {
        let mut mysql = service("mysql", ServiceState::Failed, None, ports::MYSQL, None);
        mysql.restarts = 2;
        mysql.restart_at = Some("2026-12-25T01:02:03Z".to_owned());
        assert_eq!(state_text(&mysql), "restarting");
        mysql.restart_at = None;
        assert_eq!(state_text(&mysql), "crashed");
        // A plain failure, never restarted, stays `failed`.
        mysql.restarts = 0;
        assert_eq!(state_text(&mysql), "failed");

        let mut nginx = service("nginx", ServiceState::Running, Some(42), ports::WEB, None);
        nginx.restarts = 1;
        assert_eq!(
            service_line(&nginx),
            format!(
                "nginx: running (restarted once) (pid 42, port {})",
                ports::WEB
            )
        );
        nginx.restarts = 3;
        assert_eq!(state_text(&nginx), "running (restarted 3 times)");
    }

    #[test]
    fn service_line_names_the_real_service_ids() {
        // The registry registers `nginx`, `mysql` and one `php-<line>` per
        // installed PHP line, each on the fixed port its adapter binds (D15).
        let php_port = ports::php_fpm("8.5").unwrap();

        // A live service names its pid.
        let mysql = service(
            "mysql",
            ServiceState::Running,
            Some(4242),
            ports::MYSQL,
            None,
        );
        assert_eq!(
            service_line(&mysql),
            format!("mysql: running (pid 4242, port {})", ports::MYSQL)
        );

        // A stopped service has no pid, so the line drops it.
        let php = service("php-8-5", ServiceState::Stopped, None, php_port, None);
        assert_eq!(
            service_line(&php),
            format!("php-8-5: stopped (port {php_port})")
        );
        // A site's start-up command may declare no port at all.
        let command = service(
            "site-myapp-0a1b2c3d",
            ServiceState::Running,
            Some(7),
            0,
            None,
        );
        assert_eq!(
            service_line(&command),
            "site-myapp-0a1b2c3d: running (pid 7, no port)"
        );

        // Every state renders by name; Nginx is the web front door.
        for (state, name) in [
            (ServiceState::Stopped, "stopped"),
            (ServiceState::Starting, "starting"),
            (ServiceState::Running, "running"),
            (ServiceState::Stopping, "stopping"),
            (ServiceState::Failed, "failed"),
        ] {
            let nginx = service("nginx", state, Some(99), ports::WEB, None);
            assert_eq!(
                service_line(&nginx),
                format!("nginx: {name} (pid 99, port {})", ports::WEB)
            );
        }
    }

    #[test]
    fn apply_headline_says_what_came_back() {
        let report = |supervisor_was_running: bool, restarted: &[&str]| RestartReport {
            supervisor_was_running,
            restarted: restarted.iter().map(|id| (*id).to_owned()).collect(),
            failed: Vec::new(),
            services: Vec::new(),
        };
        assert_eq!(apply_headline(&report(false, &[])), "Supervisor: started");
        assert_eq!(
            apply_headline(&report(true, &[])),
            "Supervisor: restarted; nothing was running"
        );
        assert_eq!(
            apply_headline(&report(true, &["nginx", "php-8-5"])),
            "Supervisor: restarted; back: nginx, php-8-5"
        );
        // L6: a service that failed to come back is not listed as back.
        let failed = |restarted: &[&str], failed: &[&str]| RestartReport {
            failed: failed
                .iter()
                .map(|id| ck_core::service::ServiceFailure {
                    service: (*id).to_owned(),
                    reason: format!("{id} failed to start: it exited"),
                })
                .collect(),
            ..report(true, restarted)
        };
        assert_eq!(
            apply_headline(&failed(&["nginx", "php-8-5"], &["php-8-5"])),
            "Supervisor: restarted; back: nginx"
        );
        assert_eq!(
            apply_headline(&failed(&["nginx"], &["nginx"])),
            "Supervisor: restarted; nothing came back"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn trust_lines_report_each_store() {
        let stores = TrustStores {
            system: StoreStatus::Current,
            nss: vec![
                BrowserStore {
                    label: "browsers".to_owned(),
                    status: StoreStatus::Current,
                },
                BrowserStore {
                    label: "snap:brave".to_owned(),
                    status: StoreStatus::NotInstalled,
                },
            ],
            firefox_profiles: FirefoxStores {
                profiles: 2,
                trusted: 1,
                unreadable: 0,
            },
        };
        assert_eq!(
            trust_lines(&stores),
            [
                "system store: current",
                "browsers: current",
                "snap:brave: not installed",
                "Firefox: 1 of 2 profile(s) trust the CA",
            ]
        );
    }

    #[test]
    fn status_table_rows_show_the_real_services() {
        // The port numbers are D15's own, so the exact spacing is pinned
        // with them: columns are left-aligned, two spaces apart, and no
        // line ends in spaces.
        let php_port = ports::php_fpm("8.5").unwrap();
        let services = [
            service(
                "mysql",
                ServiceState::Running,
                Some(4242),
                ports::MYSQL,
                Some("2026-11-29T01:02:03Z"),
            ),
            service("php-8-5", ServiceState::Stopped, None, php_port, None),
            service(
                "nginx",
                ServiceState::Failed,
                None,
                ports::WEB,
                Some("2026-11-29T01:02:04Z"),
            ),
        ];
        let expected = [
            "SERVICE  STATE    PID   PORT   SINCE",
            "mysql    running  4242  13306  2026-11-29T01:02:03Z",
            "php-8-5  stopped  -     19085  -",
            "nginx    failed   -     8900   2026-11-29T01:02:04Z",
        ]
        .join("\n");
        assert_eq!(status_table(&services), expected);
    }
}
