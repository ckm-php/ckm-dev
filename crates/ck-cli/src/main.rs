//! The `ck` command: a development and test tool for the core, never
//! shipped (D48). The package holds the app alone.
//!
//! Exit codes: 0 ok, 2 usage (from clap), and the rest from
//! `ck_core::ErrorCode::exit_code` (1 other, 3 supervisor unavailable,
//! 4 unknown service, 5 port in use, 6 start failed, 7 stop failed, 8 busy,
//! 9 version mismatch).

// The hidden Linux helper's file arguments, and the site command's web root
// on every OS.
use std::path::PathBuf;
use std::process::ExitCode;

use ck_core::{Error, Paths, Result, branding, supervisor};
use clap::{Args, Parser, Subcommand, ValueEnum};

mod commands;
mod output;

/// Manage the local development environment.
#[derive(Parser)]
#[command(name = branding::COMMAND, version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the supervisor and every service.
    Status(JsonFlag),
    /// Start a service, starting the supervisor first if needed.
    Start {
        service: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Stop a service, starting the supervisor first if needed.
    Stop {
        service: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Stop a service, then start it again, starting the supervisor first
    /// if needed.
    Restart {
        service: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Manage the background supervisor.
    Supervisor {
        #[command(subcommand)]
        command: SupervisorCommand,
    },
    /// Show the build, profile, folders and IPC endpoint. Creates nothing.
    Paths(JsonFlag),
    /// Restart the supervisor so site and runtime changes are rendered, then
    /// put back exactly the services that were running (the window's Apply
    /// changes & restart).
    Apply(JsonFlag),
    /// The elevated half of `ck hosts sync` (hidden): validate the rendered
    /// block against the user's site store, then merge it into the hosts
    /// file. Nothing here elevates; the sync that launched this did.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    HostsApply {
        /// The rendered block, written by the sync that elevates us.
        #[arg(long, value_parser = absolute_path)]
        rendered: PathBuf,
        /// The user's site store, re-read and cross-checked as root.
        #[arg(long, value_parser = absolute_path)]
        sites: PathBuf,
    },
    /// The elevated half of `ck trust sync` (hidden): validate the profile's
    /// CA, then install it into the system store. Nothing here elevates.
    #[cfg(all(target_os = "linux", feature = "certs"))]
    #[command(hide = true)]
    TrustApply {
        /// The profile's own CA, re-validated as root before anything is
        /// installed.
        #[arg(long, value_parser = absolute_path)]
        ca: PathBuf,
    },
    /// The elevated half of `ck trust remove` (hidden): take the CA back out
    /// of the system store. Nothing here elevates.
    #[cfg(all(target_os = "linux", feature = "certs"))]
    #[command(hide = true)]
    TrustRemove,
    /// Manage the sites this profile serves.
    Site {
        #[command(subcommand)]
        command: SiteCommand,
    },
    /// A PHP line's settings and extensions (Linux only, D26). A
    /// change restarts the engine and is kept only when PHP and the
    /// services that ran accept it; otherwise the previous settings come
    /// back.
    Php {
        #[command(subcommand)]
        command: PhpCommand,
    },
    /// PostgreSQL's password for `postgres` on 127.0.0.1 (Unix). The private
    /// socket never asks for it, and the password itself is never stored.
    Postgresql {
        #[command(subcommand)]
        command: PostgresqlCommand,
    },
    /// MySQL's password for `root` on 127.0.0.1 (Unix). The private socket
    /// never asks for it, and the password itself is never stored.
    Mysql {
        #[command(subcommand)]
        command: MysqlCommand,
    },
    /// Sync the sites' hosts lines into the system hosts file (Linux
    /// only, D26).
    #[cfg(target_os = "linux")]
    Hosts {
        #[command(subcommand)]
        command: HostsCommand,
    },
    /// Install the profile's local CA into the system trust store (Linux
    /// only, D26).
    #[cfg(target_os = "linux")]
    Trust {
        #[command(subcommand)]
        command: TrustCommand,
    },
    /// Install a runtime version from the signed catalog. Nginx, MySQL,
    /// PostgreSQL, Valkey, Mailpit, phpMyAdmin, Adminer and Composer default
    /// to the newest version for this computer; PHP and Node need one.
    /// Adminer needs a PHP 8.0 or newer installed first. One version of each
    /// service and one patch per PHP line or Node major (Linux and macOS): a
    /// second is refused, so update it instead. The running services are
    /// restarted around it; Composer's and Node's installs leave them alone.
    #[cfg(feature = "net")]
    Install {
        name: String,
        version: Option<String>,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Install and select a newer PHP patch, or a newer Nginx, MySQL,
    /// PostgreSQL, Valkey, Mailpit, phpMyAdmin or Adminer version, keeping it only when its
    /// service starts on it (Linux and macOS). The running services are
    /// restarted around it. `ck update composer` takes no version: it
    /// installs the newest Composer and removes the older ones, with no
    /// restart. `ck update node <major>` does the same within that major.
    #[cfg(feature = "net")]
    Update {
        name: String,
        version: Option<String>,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Select an installed PHP, Nginx, MySQL, PostgreSQL, Valkey, Mailpit,
    /// phpMyAdmin or Adminer version, including a rollback (Linux and macOS). The running
    /// services are restarted around it.
    #[cfg(feature = "net")]
    Use {
        name: String,
        version: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Remove an installed PHP, Node, Nginx, MySQL, PostgreSQL, Valkey,
    /// Mailpit, phpMyAdmin, Adminer or Composer version (Linux and macOS). The running
    /// services are restarted around it, except for Composer and Node. The
    /// databases' data folders are kept. With `--all`, take CK
    /// Dev off this computer for you instead (Linux): stop the engine, take
    /// the local CA out of your browsers' stores and remove start at login
    /// and the terminal commands; then `sudo apt remove ck-dev` removes the
    /// rest.
    #[cfg(feature = "net")]
    Uninstall {
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        #[arg(required_unless_present = "all")]
        version: Option<String>,
        /// Remove CK Dev for this user instead of one runtime version.
        #[arg(long, conflicts_with_all = ["name", "version"])]
        all: bool,
        /// With `--all`, also delete the data folder: every database and
        /// installed runtime. Site folders are never touched.
        #[arg(long, conflicts_with_all = ["name", "version"])]
        purge_data: bool,
        /// With `--all`, do not ask first (needed when not on a terminal).
        #[arg(long, conflicts_with_all = ["name", "version"])]
        yes: bool,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// List installed runtime versions.
    #[cfg(feature = "net")]
    Installed(JsonFlag),
}

#[derive(Subcommand)]
enum SupervisorCommand {
    /// Stop every service, then the supervisor.
    Stop(JsonFlag),
    /// Run the supervisor in this process.
    #[command(hide = true)]
    Run {
        /// Started by `ck start` or `ck stop`: leave the caller's session.
        #[arg(long)]
        detached: bool,
    },
}

#[derive(Args, Clone, Copy)]
struct JsonFlag {
    /// Print one JSON document on stdout instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum SiteCommand {
    /// List the sites, each with its domain, line, folders and HTTPS.
    List(JsonFlag),
    /// Add a site. `--php` defaults to the newest installed PHP line.
    /// Everything it needs is rendered at the next supervisor start.
    Add {
        slug: String,
        /// The site directory: an existing folder outside CK Dev's own
        /// data folder.
        root: PathBuf,
        /// The PHP minor line the site is served on ("8.5").
        #[arg(long)]
        php: Option<String>,
        /// What the site does with a request's URL.
        #[arg(long, value_enum, default_value_t = RewritePreset::CleanUrls)]
        rewrite: RewritePreset,
        /// The running directory: the folder inside the site directory
        /// that is served ("public"). Default: the site directory itself.
        #[arg(long)]
        web_dir: Option<String>,
        /// Serve the site over HTTP only, with no certificate.
        #[arg(long)]
        no_https: bool,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Change a site's directory and, with --web-dir, its running directory;
    /// both must exist.
    Dir {
        slug: String,
        /// The site directory.
        root: PathBuf,
        /// The running directory inside it. Default: the one the site
        /// already has; `--web-dir ''` serves the site directory itself.
        #[arg(long)]
        web_dir: Option<String>,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Turn a site's HTTPS on or off. Off never removes the local CA.
    Https {
        slug: String,
        state: Switch,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Change a site's URL rewrite: a preset, or custom Nginx rules from a
    /// file. Served at the next supervisor start.
    Rewrite {
        slug: String,
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        preset: Option<RewritePreset>,
        /// Custom rules for the site's server block.
        #[arg(long)]
        file: Option<PathBuf>,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Change a site's PHP line.
    Line {
        slug: String,
        line: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Set the Node major the terminal commands use in a site's folder, or
    /// `none`. A `.nvmrc` or `.node-version` file there comes first.
    Node {
        slug: String,
        /// A Node major ("22"), or `none`.
        major: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Set a site's start-up command from a script file, run by /bin/sh
    /// in the site directory with the services, or `none`. Applies at the
    /// next supervisor start (ck apply). Not on Windows yet.
    Startup {
        slug: String,
        /// `none` takes the command away.
        #[arg(
            required_unless_present = "file",
            conflicts_with_all = ["file", "port"],
            value_parser = ["none"]
        )]
        none: Option<String>,
        /// The script (at most 4 KiB).
        #[arg(long)]
        file: Option<PathBuf>,
        /// The loopback port the command listens on, awaited at its start;
        /// without one it is started once it stays alive 2 seconds.
        #[arg(long, requires = "file")]
        port: Option<u16>,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Remove a site from the list.
    Remove {
        slug: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
}

#[derive(Subcommand)]
enum PhpCommand {
    /// The extensions of a line's build: on or off, built in, default or
    /// optional.
    Ext {
        #[command(subcommand)]
        command: ExtCommand,
    },
    /// Set one php.ini value by its PHP name: memory_limit,
    /// upload_max_filesize, post_max_size (sizes in MB, as 256M or 1G),
    /// max_execution_time, max_input_time (seconds), max_input_vars,
    /// display_errors, short_open_tag, opcache.enable (on or off),
    /// error_reporting (all, no_deprecated or errors_only) or
    /// date.timezone. `default` clears the value.
    Set {
        /// The PHP minor line ("8.5").
        line: String,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
}

#[derive(Subcommand)]
enum PostgresqlCommand {
    /// Ask for a password on 127.0.0.1, or ask for none again. Applied by a
    /// reload while PostgreSQL runs, and kept only when the logins check out.
    Password {
        #[command(subcommand)]
        command: PasswordCommand,
    },
}

#[derive(Subcommand)]
enum MysqlCommand {
    /// Ask for a password on 127.0.0.1, or ask for none again. Applied
    /// while MySQL runs, and kept only when the logins check out.
    Password {
        #[command(subcommand)]
        command: PasswordCommand,
    },
}

#[derive(Subcommand)]
enum PasswordCommand {
    /// Set the password, read as one line from stdin: 8 to 128 printable
    /// ASCII characters, no spaces.
    Set(JsonFlag),
    /// Ask for no password on 127.0.0.1 again, and remove the password.
    Clear(JsonFlag),
}

#[derive(Subcommand)]
enum ExtCommand {
    /// List the line's extensions.
    List {
        line: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Turn an optional or default extension on.
    Enable {
        line: String,
        name: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
    /// Turn an optional or default extension off.
    Disable {
        line: String,
        name: String,
        #[command(flatten)]
        flag: JsonFlag,
    },
}

/// The URL rewrite presets, for `ck site add` and `ck site rewrite`.
#[derive(Clone, Copy, ValueEnum)]
enum RewritePreset {
    CleanUrls,
    FrontController,
    None,
}

impl RewritePreset {
    /// The id the store names the preset by.
    fn id(self) -> &'static str {
        match self {
            Self::CleanUrls => "clean_urls",
            Self::FrontController => "front_controller",
            Self::None => "none",
        }
    }
}

/// `on` or `off`, for `ck site https`.
#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
enum HostsCommand {
    /// Whether the system hosts file holds the sites' current block.
    Status(JsonFlag),
    /// Sync the block, elevating only when it would change something.
    Sync(JsonFlag),
}

#[derive(Subcommand)]
enum TrustCommand {
    /// Whether the system store holds this profile's local CA.
    Status(JsonFlag),
    /// Install the local CA, elevating once.
    Sync(JsonFlag),
    /// Remove the local CA from the system store, elevating once.
    Remove(JsonFlag),
}

impl Command {
    /// Whether this command reports in JSON, errors included.
    fn json(&self) -> bool {
        match self {
            Self::Status(flag) | Self::Paths(flag) | Self::Apply(flag) => flag.json,
            Self::Start { flag, .. } | Self::Stop { flag, .. } | Self::Restart { flag, .. } => {
                flag.json
            }
            Self::Supervisor { command } => match command {
                SupervisorCommand::Stop(flag) => flag.json,
                SupervisorCommand::Run { .. } => false,
            },
            Self::Site { command } => match command {
                SiteCommand::List(flag)
                | SiteCommand::Add { flag, .. }
                | SiteCommand::Dir { flag, .. }
                | SiteCommand::Https { flag, .. }
                | SiteCommand::Rewrite { flag, .. }
                | SiteCommand::Line { flag, .. }
                | SiteCommand::Node { flag, .. }
                | SiteCommand::Startup { flag, .. }
                | SiteCommand::Remove { flag, .. } => flag.json,
            },
            Self::Php { command } => match command {
                PhpCommand::Set { flag, .. } => flag.json,
                PhpCommand::Ext { command } => match command {
                    ExtCommand::List { flag, .. }
                    | ExtCommand::Enable { flag, .. }
                    | ExtCommand::Disable { flag, .. } => flag.json,
                },
            },
            Self::Postgresql {
                command:
                    PostgresqlCommand::Password {
                        command: PasswordCommand::Set(flag) | PasswordCommand::Clear(flag),
                    },
            }
            | Self::Mysql {
                command:
                    MysqlCommand::Password {
                        command: PasswordCommand::Set(flag) | PasswordCommand::Clear(flag),
                    },
            } => flag.json,
            #[cfg(target_os = "linux")]
            Self::Hosts { command } => match command {
                HostsCommand::Status(flag) | HostsCommand::Sync(flag) => flag.json,
            },
            #[cfg(target_os = "linux")]
            Self::Trust { command } => match command {
                TrustCommand::Status(flag)
                | TrustCommand::Sync(flag)
                | TrustCommand::Remove(flag) => flag.json,
            },
            #[cfg(feature = "net")]
            Self::Install { flag, .. }
            | Self::Update { flag, .. }
            | Self::Use { flag, .. }
            | Self::Uninstall { flag, .. }
            | Self::Installed(flag) => flag.json,
            #[cfg(target_os = "linux")]
            Self::HostsApply { .. } => false,
            #[cfg(all(target_os = "linux", feature = "certs"))]
            Self::TrustApply { .. } | Self::TrustRemove => false,
        }
    }
}

/// A path an elevated helper reads as root: absolute only, because root
/// resolves nothing against its working folder.
#[cfg(target_os = "linux")]
fn absolute_path(value: &str) -> std::result::Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("the path must be absolute".to_owned())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.command.json();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            output::print_error(&error, json);
            ExitCode::from(error.code().exit_code())
        }
    }
}

/// Runs `command` on a current-thread runtime, which the supervisor and the
/// client both expect.
///
/// A detached supervisor leaves the caller's session first, while this
/// process has one thread and holds no descriptor of its own.
fn run(command: Command) -> Result<()> {
    let detach = matches!(
        command,
        Command::Supervisor {
            command: SupervisorCommand::Run { detached: true }
        }
    );
    if detach {
        supervisor::detach()?;
    }
    let paths = Paths::current()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::os("start the async runtime", e))?;
    runtime.block_on(dispatch(command, paths))
}

async fn dispatch(command: Command, paths: Paths) -> Result<()> {
    match command {
        Command::Status(flag) => commands::status(&paths, flag.json).await,
        Command::Apply(flag) => commands::apply(&paths, flag.json).await,
        Command::Start { service, flag } => commands::start(&paths, &service, flag.json).await,
        Command::Stop { service, flag } => commands::stop(&paths, &service, flag.json).await,
        Command::Restart { service, flag } => {
            commands::restart_service(&paths, &service, flag.json).await
        }
        Command::Supervisor { command } => match command {
            SupervisorCommand::Stop(flag) => commands::supervisor_stop(&paths, flag.json).await,
            SupervisorCommand::Run { .. } => commands::supervisor_run(paths).await,
        },
        Command::Paths(flag) => commands::paths(paths, flag.json),
        Command::Site { command } => match command {
            SiteCommand::List(flag) => commands::site_list(paths, flag.json),
            SiteCommand::Add {
                slug,
                root,
                php,
                rewrite,
                web_dir,
                no_https,
                flag,
            } => commands::site_add(
                paths,
                commands::NewSite {
                    slug: &slug,
                    root: &root,
                    php_line: php.as_deref(),
                    rewrite: rewrite.id(),
                    web_dir: web_dir.unwrap_or_default(),
                    https: !no_https,
                },
                flag.json,
            ),
            SiteCommand::Dir {
                slug,
                root,
                web_dir,
                flag,
            } => commands::site_dir(paths, &slug, root, web_dir, flag.json),
            SiteCommand::Https { slug, state, flag } => {
                commands::site_https(paths, &slug, matches!(state, Switch::On), flag.json)
            }
            SiteCommand::Rewrite {
                slug,
                preset,
                file,
                flag,
            } => commands::site_rewrite(
                paths,
                &slug,
                preset.map(RewritePreset::id),
                file.as_deref(),
                flag.json,
            ),
            SiteCommand::Line { slug, line, flag } => {
                commands::site_line(paths, &slug, &line, flag.json)
            }
            SiteCommand::Node { slug, major, flag } => {
                let major = (major != "none").then_some(major.as_str());
                commands::site_node(paths, &slug, major, flag.json)
            }
            SiteCommand::Startup {
                slug,
                file,
                port,
                flag,
                ..
            } => commands::site_startup(paths, &slug, file.as_deref(), port, flag.json),
            SiteCommand::Remove { slug, flag } => {
                commands::site_remove(paths, &slug, flag.json).await
            }
        },
        Command::Php { command } => match command {
            PhpCommand::Set {
                line,
                key,
                value,
                flag,
            } => commands::php_set(&paths, &line, &key, &value, flag.json).await,
            PhpCommand::Ext { command } => match command {
                ExtCommand::List { line, flag } => commands::php_ext_list(&paths, &line, flag.json),
                ExtCommand::Enable { line, name, flag } => {
                    commands::php_ext(&paths, &line, &name, true, flag.json).await
                }
                ExtCommand::Disable { line, name, flag } => {
                    commands::php_ext(&paths, &line, &name, false, flag.json).await
                }
            },
        },
        Command::Postgresql {
            command: PostgresqlCommand::Password { command },
        } => match command {
            PasswordCommand::Set(flag) => {
                commands::postgresql_password(&paths, true, flag.json).await
            }
            PasswordCommand::Clear(flag) => {
                commands::postgresql_password(&paths, false, flag.json).await
            }
        },
        Command::Mysql {
            command: MysqlCommand::Password { command },
        } => match command {
            PasswordCommand::Set(flag) => commands::mysql_password(&paths, true, flag.json).await,
            PasswordCommand::Clear(flag) => {
                commands::mysql_password(&paths, false, flag.json).await
            }
        },
        #[cfg(target_os = "linux")]
        Command::Hosts { command } => match command {
            HostsCommand::Status(flag) => commands::hosts_status(paths, flag.json),
            HostsCommand::Sync(flag) => commands::hosts_sync(paths, flag.json),
        },
        #[cfg(target_os = "linux")]
        Command::Trust { command } => match command {
            TrustCommand::Status(flag) => commands::trust_status(paths, flag.json),
            TrustCommand::Sync(flag) => commands::trust_sync(paths, flag.json),
            TrustCommand::Remove(flag) => commands::trust_remove(paths, flag.json),
        },
        #[cfg(target_os = "linux")]
        Command::HostsApply { rendered, sites } => commands::hosts_apply(&rendered, &sites),
        #[cfg(all(target_os = "linux", feature = "certs"))]
        Command::TrustApply { ca } => commands::trust_apply(&ca),
        #[cfg(all(target_os = "linux", feature = "certs"))]
        Command::TrustRemove => commands::trust_remove_helper(),
        #[cfg(feature = "net")]
        Command::Install {
            name,
            version,
            flag,
        } => {
            let policy = ck_core::download::policy::TransportPolicy::current(paths.profile);
            let transport = ck_net::HttpTransport::new(&policy);
            commands::install(&paths, &transport, &name, version.as_deref(), flag.json).await
        }
        #[cfg(feature = "net")]
        Command::Update {
            name,
            version,
            flag,
        } => {
            let policy = ck_core::download::policy::TransportPolicy::current(paths.profile);
            let transport = ck_net::HttpTransport::new(&policy);
            commands::update(&paths, &transport, &name, version.as_deref(), flag.json).await
        }
        #[cfg(feature = "net")]
        Command::Use {
            name,
            version,
            flag,
        } => commands::select(&paths, &name, &version, flag.json).await,
        #[cfg(feature = "net")]
        Command::Uninstall {
            name,
            version,
            all,
            purge_data,
            yes,
            flag,
        } => match (all, name, version) {
            (true, _, _) => commands::uninstall_all(&paths, purge_data, yes, flag.json).await,
            (false, Some(name), Some(version)) => {
                commands::uninstall(&paths, &name, &version, flag.json).await
            }
            // clap requires both without `--all`.
            (false, _, _) => Err(Error::Internal(
                "name a runtime and its version, or pass --all".to_owned(),
            )),
        },
        #[cfg(feature = "net")]
        Command::Installed(flag) => commands::installed(&paths, flag.json),
    }
}

#[cfg(all(test, feature = "net"))]
mod tests {
    use clap::Parser as _;

    use super::{
        Cli, Command, ExtCommand, MysqlCommand, PasswordCommand, PhpCommand, PostgresqlCommand,
        SiteCommand, Switch,
    };
    use crate::commands::{Confirm, confirmation};

    #[test]
    fn install_commands_parse_and_report_json() {
        let cli = Cli::try_parse_from(["ck", "install", "php", "8.5.13-ck1", "--json"])
            .expect("parse install");
        assert!(cli.command.json());
        let Command::Install { name, version, .. } = cli.command else {
            panic!("install command was not parsed");
        };
        assert_eq!(name, "php");
        assert_eq!(version.as_deref(), Some("8.5.13-ck1"));

        // The single slots and the tools may leave the version out: the
        // newest is installed.
        for runtime in [
            "nginx",
            "mysql",
            "postgresql",
            "valkey",
            "mailpit",
            "phpmyadmin",
            "adminer",
            "composer",
        ] {
            let cli = Cli::try_parse_from(["ck", "install", runtime]).expect("parse install");
            let Command::Install { name, version, .. } = cli.command else {
                panic!("install command was not parsed");
            };
            assert_eq!((name.as_str(), version), (runtime, None));
        }
        // `ck update composer` names no version; `commands::update` refuses
        // a missing version for every other runtime.
        let cli = Cli::try_parse_from(["ck", "update", "composer"]).expect("parse update");
        let Command::Update { name, version, .. } = cli.command else {
            panic!("update command was not parsed");
        };
        assert_eq!((name.as_str(), version), ("composer", None));

        // PostgreSQL's version has two numbers.
        let cli = Cli::try_parse_from(["ck", "update", "postgresql", "18.8-20261230-01"])
            .expect("parse update");
        let Command::Update { name, version, .. } = cli.command else {
            panic!("update command was not parsed");
        };
        assert_eq!(
            (name.as_str(), version.as_deref()),
            ("postgresql", Some("18.8-20261230-01"))
        );

        // `ck update node` names the major that it stays within.
        let cli = Cli::try_parse_from(["ck", "update", "node", "22"]).expect("parse update");
        let Command::Update { name, version, .. } = cli.command else {
            panic!("update command was not parsed");
        };
        assert_eq!((name.as_str(), version.as_deref()), ("node", Some("22")));

        let cli = Cli::try_parse_from(["ck", "installed", "--json"]).expect("parse installed");
        assert!(cli.command.json());
        assert!(matches!(cli.command, Command::Installed(_)));

        let cli = Cli::try_parse_from(["ck", "apply", "--json"]).expect("parse apply");
        assert!(cli.command.json());
        assert!(matches!(cli.command, Command::Apply(_)));

        for verb in ["update", "use", "uninstall"] {
            let cli = Cli::try_parse_from(["ck", verb, "php", "8.5.13-ck1", "--json"])
                .expect("parse PHP maintenance command");
            assert!(cli.command.json());
        }
    }

    #[test]
    fn site_folder_https_and_restart_commands_parse() {
        let cli = Cli::try_parse_from([
            "ck",
            "site",
            "add",
            "myapp",
            "/srv/myapp",
            "--web-dir",
            "public",
            "--no-https",
        ])
        .expect("parse site add");
        let Command::Site {
            command: SiteCommand::Add {
                web_dir, no_https, ..
            },
        } = cli.command
        else {
            panic!("site add was not parsed");
        };
        assert_eq!((web_dir.as_deref(), no_https), (Some("public"), true));

        #[cfg(target_os = "linux")]
        {
            let hosts_apply = |rendered: &str, sites: &str| {
                Cli::try_parse_from([
                    "ck",
                    "hosts-apply",
                    "--rendered",
                    rendered,
                    "--sites",
                    sites,
                ])
            };
            assert!(hosts_apply("/r", "/s").is_ok());
            assert!(hosts_apply("r", "/s").is_err());
            assert!(hosts_apply("/r", "./s").is_err());
        }

        let cli = Cli::try_parse_from(["ck", "site", "https", "myapp", "off", "--json"])
            .expect("parse site https");
        assert!(cli.command.json());
        assert!(matches!(
            cli.command,
            Command::Site {
                command: SiteCommand::Https {
                    state: Switch::Off,
                    ..
                }
            }
        ));
        assert!(Cli::try_parse_from(["ck", "site", "https", "myapp", "maybe"]).is_err());

        let rewrite = |args: &[&str]| {
            Cli::try_parse_from(["ck", "site", "rewrite", "myapp"].iter().chain(args))
        };
        assert!(rewrite(&["front-controller"]).is_ok());
        assert!(rewrite(&["--file", "rules.conf"]).is_ok());
        assert!(rewrite(&[]).is_err());
        assert!(rewrite(&["none", "--file", "rules.conf"]).is_err());

        let cli = Cli::try_parse_from(["ck", "site", "dir", "myapp", "/srv/myapp"])
            .expect("parse site dir");
        assert!(matches!(
            cli.command,
            Command::Site {
                command: SiteCommand::Dir { web_dir: None, .. }
            }
        ));
        let cli =
            Cli::try_parse_from(["ck", "site", "dir", "myapp", "/srv/myapp", "--web-dir", ""])
                .expect("parse site dir with an empty running directory");
        assert!(matches!(
            cli.command,
            Command::Site {
                command: SiteCommand::Dir { web_dir: Some(ref dir), .. }
            } if dir.is_empty()
        ));

        let cli = Cli::try_parse_from(["ck", "site", "node", "myapp", "none", "--json"])
            .expect("parse site node");
        assert!(cli.command.json());
        assert!(matches!(
            cli.command,
            Command::Site {
                command: SiteCommand::Node { ref major, .. }
            } if major == "none"
        ));
        assert!(Cli::try_parse_from(["ck", "site", "node", "myapp"]).is_err());

        let cli = Cli::try_parse_from([
            "ck", "site", "startup", "myapp", "--file", "up.sh", "--port", "25432",
        ])
        .expect("parse site startup");
        assert!(matches!(
            cli.command,
            Command::Site {
                command: SiteCommand::Startup {
                    file: Some(_),
                    port: Some(25432),
                    ..
                }
            }
        ));
        assert!(Cli::try_parse_from(["ck", "site", "startup", "myapp", "none"]).is_ok());
        for refused in [
            &["ck", "site", "startup", "myapp"][..],
            &["ck", "site", "startup", "myapp", "other"],
            &["ck", "site", "startup", "myapp", "none", "--file", "up.sh"],
            &["ck", "site", "startup", "myapp", "none", "--port", "25432"],
        ] {
            assert!(Cli::try_parse_from(refused).is_err(), "{refused:?}");
        }

        let cli = Cli::try_parse_from(["ck", "restart", "nginx"]).expect("parse restart");
        assert!(matches!(cli.command, Command::Restart { .. }));
    }

    /// `ck php set` takes a key and a value, a negative one too; `ck php
    /// ext` takes a line and an extension. The values themselves are read
    /// by `php_settings::set_ini` (unknown key, bad value).
    #[test]
    fn php_commands_parse() {
        let cli = Cli::try_parse_from(["ck", "php", "set", "8.5", "memory_limit", "-1", "--json"])
            .expect("parse php set");
        assert!(cli.command.json());
        let Command::Php {
            command: PhpCommand::Set {
                line, key, value, ..
            },
        } = cli.command
        else {
            panic!("php set was not parsed");
        };
        assert_eq!(
            (line.as_str(), key.as_str(), value.as_str()),
            ("8.5", "memory_limit", "-1")
        );

        let cli = Cli::try_parse_from(["ck", "php", "ext", "disable", "8.5", "xsl"])
            .expect("parse php ext disable");
        assert!(matches!(
            cli.command,
            Command::Php {
                command: PhpCommand::Ext {
                    command: ExtCommand::Disable { ref name, .. }
                }
            } if name == "xsl"
        ));
        let cli = Cli::try_parse_from(["ck", "php", "ext", "list", "8.5", "--json"])
            .expect("parse php ext list");
        assert!(cli.command.json());

        for args in [
            &["ck", "php", "set", "8.5", "memory_limit"][..],
            &["ck", "php", "ext", "enable", "8.5"][..],
            &["ck", "php", "ext", "toggle", "8.5", "xsl"][..],
        ] {
            assert!(
                Cli::try_parse_from(args.iter().copied()).is_err(),
                "{args:?} must be refused"
            );
        }
    }

    /// The password is read from stdin only: no argument takes it.
    #[test]
    fn a_database_password_never_comes_from_an_argument() {
        let cli = Cli::try_parse_from(["ck", "postgresql", "password", "set", "--json"])
            .expect("parse postgresql password set");
        assert!(cli.command.json());
        assert!(matches!(
            cli.command,
            Command::Postgresql {
                command: PostgresqlCommand::Password {
                    command: PasswordCommand::Set(_)
                }
            }
        ));
        let cli = Cli::try_parse_from(["ck", "mysql", "password", "set", "--json"])
            .expect("parse mysql password set");
        assert!(cli.command.json());
        assert!(matches!(
            cli.command,
            Command::Mysql {
                command: MysqlCommand::Password {
                    command: PasswordCommand::Set(_)
                }
            }
        ));
        for name in ["postgresql", "mysql"] {
            let cli = Cli::try_parse_from(["ck", name, "password", "clear"])
                .expect("parse password clear");
            assert!(!cli.command.json());
            for args in [
                &["ck", name, "password", "set", "pencil-pencil"][..],
                &["ck", name, "password", "set", "--password", "pencil-pencil"][..],
                &["ck", name, "password"][..],
            ] {
                assert!(
                    Cli::try_parse_from(args.iter().copied()).is_err(),
                    "{args:?} must be refused"
                );
            }
        }
    }

    #[test]
    fn uninstall_all_stands_alone_and_asks_first() {
        let cli = Cli::try_parse_from(["ck", "uninstall", "--all", "--purge-data", "--yes"])
            .expect("parse uninstall --all");
        let Command::Uninstall {
            name,
            version,
            all,
            purge_data,
            yes,
            ..
        } = cli.command
        else {
            panic!("uninstall was not parsed");
        };
        assert_eq!(
            (name, version, all, purge_data, yes),
            (None, None, true, true, true)
        );

        // `--all` conflicts with a runtime; the flags need `--all`; a
        // runtime still needs both its name and version.
        for args in [
            &["ck", "uninstall", "--all", "php"][..],
            &["ck", "uninstall", "--all", "php", "8.5.13-ck1"][..],
            &["ck", "uninstall", "php", "8.5.13-ck1", "--yes"][..],
            &["ck", "uninstall", "php", "8.5.13-ck1", "--purge-data"][..],
            &["ck", "uninstall", "php"][..],
            &["ck", "uninstall"][..],
        ] {
            assert!(
                Cli::try_parse_from(args.iter().copied()).is_err(),
                "{args:?} must be refused"
            );
        }

        // Without `--yes` it asks on a terminal and refuses anywhere else.
        assert_eq!(confirmation(true, false), Confirm::Go);
        assert_eq!(confirmation(true, true), Confirm::Go);
        assert_eq!(confirmation(false, true), Confirm::Ask);
        assert_eq!(confirmation(false, false), Confirm::Refuse);
    }
}
