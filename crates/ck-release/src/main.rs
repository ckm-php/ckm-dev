//! `ck-release`: the release tool of the PHP build pipeline. Never shipped.
//!
//! Exit codes: 0 ok, 1 any failure (one `ck-release: <message>` line on
//! stderr), 2 usage (from clap). Data goes to stdout only.

use std::env;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::SystemTime;

use ck_core::catalog::schema::{Arch, Os, Platform, RuntimeName, RuntimeVersion, Sha256Digest};
use ck_core::catalog::trust::Trust;
use ck_core::download::policy::TransportPolicy;
use ck_core::paths::Profile;
use ck_release::assets::{self, Files};
use ck_release::key::{self, KeySource};
use ck_release::lock::{
    Inputs, LockEntry, Manifest, SignatureKind, Stack, default_lock_path, default_manifest_path,
};
use ck_release::pack::{self, PackSpec};
use ck_release::payload::{self, AppChange, Change, PayloadSpec};
use ck_release::sign::{self, Previous, SignRequest};
use ck_release::version::LineRule;
use ck_release::{Error, Result, base, notes, parse_cpu, parse_os, release_prefix, version};
use clap::error::ErrorKind;
use clap::{Args, CommandFactory as _, Parser, Subcommand};
use time::OffsetDateTime;

/// Release tool for ck-dev's own runtime builds.
#[derive(Parser)]
#[command(name = "ck-release", arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read or change the pins (catalog/sources.lock.json) and the PHP lines
    /// (catalog/php-lines.json).
    Lock {
        #[command(flatten)]
        files: LockFiles,
        #[command(subcommand)]
        command: LockCommand,
    },
    /// Pack a relocated runtime folder and write its descriptor.
    Pack {
        /// The folder whose contents become the archive.
        root: PathBuf,
        /// The archive; its file name must be <name>-<version>-<os>-<cpu>.tar.gz.
        #[arg(long)]
        out: PathBuf,
        /// Where to write the descriptor JSON.
        #[arg(long)]
        descriptor: PathBuf,
        #[arg(long, value_parser = parse_name)]
        name: RuntimeName,
        #[arg(long, value_parser = parse_version)]
        version: RuntimeVersion,
        /// linux or macos.
        #[arg(long, value_parser = parse_os)]
        os: Os,
        /// x86_64 or aarch64.
        #[arg(long, value_parser = parse_cpu)]
        cpu: Arch,
        /// SPDX licence expression for the catalog entry.
        #[arg(long)]
        license: String,
    },
    /// Build the unsigned catalog payload.
    Payload {
        #[command(subcommand)]
        command: PayloadCommand,
    },
    /// Check the release notes files (catalog/notes).
    Notes {
        #[command(subcommand)]
        command: NotesCommand,
    },
    /// Check a payload against the downloaded release files.
    Assets {
        #[command(subcommand)]
        command: AssetsCommand,
    },
    /// Sign a payload into a catalog envelope (Linux and macOS, never in CI).
    Sign {
        /// The payload, as `payload build` wrote it.
        #[arg(long)]
        payload: PathBuf,
        /// The unencrypted key PEM: `-` for stdin, or a mode-0600 file.
        /// Omitted, the owner's default key A is read from
        /// `~/.ck-dev-keys/ck-catalog-key-a.pem` (D28: passphrase-free).
        #[arg(long, value_parser = KeySource::parse)]
        key: Option<KeySource>,
        /// Where to write the envelope.
        #[arg(long)]
        out: PathBuf,
        /// The last published envelope; the new sequence must be higher.
        #[arg(long, required_unless_present = "first", conflicts_with = "first")]
        previous: Option<PathBuf>,
        /// No catalog was published before; the output must not exist.
        #[arg(long)]
        first: bool,
    },
    /// Check an envelope with the keys compiled into this build.
    Verify {
        /// The envelope.
        envelope: PathBuf,
        /// The payload file the envelope must hold, byte for byte.
        #[arg(long)]
        payload: Option<PathBuf>,
    },
    /// Inspect a signing key (Linux and macOS, never in CI).
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Print the next dated version of a runtime, or check one before its
    /// release.
    Version {
        #[command(subcommand)]
        command: VersionCommand,
    },
}

#[derive(Args)]
struct LockFiles {
    /// The lock file [default: catalog/sources.lock.json in this repository].
    #[arg(long, global = true)]
    lock: Option<PathBuf>,
    /// The PHP lines [default: catalog/php-lines.json in this repository].
    #[arg(long, global = true)]
    manifest: Option<PathBuf>,
}

#[derive(Subcommand)]
enum LockCommand {
    /// Check both files and the rules between them.
    Check {
        /// Lines about to be published, such as 8.5: fail, not warn, when
        /// one is past php.net's security support without its patches (D49).
        #[arg(long, num_args = 1.., value_name = "LINE")]
        release: Vec<String>,
    },
    /// Print entries, one tab-separated line each:
    /// name version url sha256 size license signature file.
    Export {
        /// Only the libraries and tools this stack builds, one per name.
        #[arg(long, conflicts_with = "line")]
        stack: Option<Stack>,
        /// Only the php source of this line, such as 8.5.
        #[arg(long)]
        line: Option<String>,
    },
    /// Add or replace one pin. With `remove`, the only writer of the lock.
    Set {
        #[arg(value_parser = parse_name)]
        name: RuntimeName,
        #[arg(value_parser = parse_version)]
        version: RuntimeVersion,
        #[arg(long)]
        url: String,
        /// 64 lower-case hex characters.
        #[arg(long, value_parser = parse_sha256)]
        sha256: Sha256Digest,
        /// Exact size in bytes.
        #[arg(long)]
        size: u64,
        /// SPDX licence expression.
        #[arg(long)]
        license: String,
        /// What was checked upstream besides the pin.
        #[arg(long, value_enum)]
        signature: SignatureKind,
        /// The SHA256 of the line's 0000-security.patch: a php-patches pin
        /// only, and required there.
        #[arg(long, value_parser = parse_sha256)]
        patch_sha256: Option<Sha256Digest>,
    },
    /// Remove one pin. Fails when it is not there.
    Remove {
        #[arg(value_parser = parse_name)]
        name: RuntimeName,
        #[arg(value_parser = parse_version)]
        version: RuntimeVersion,
    },
    /// Print what the build needs about one PHP line, as key<TAB>value lines.
    Line {
        /// The minor line, such as 8.5.
        line: String,
        /// Also when the line names a security branch but has no
        /// php-patches pin yet: its commit and patch SHA256 read none. For
        /// refresh-pins.sh php-backport only, never for a build.
        #[arg(long)]
        without_patches_pin: bool,
    },
}

#[derive(Subcommand)]
enum PayloadCommand {
    /// Measure the downloaded release files and write one unsigned payload.
    Build {
        /// The served catalog envelope to build on: its entries are carried
        /// as signed, only the new releases are measured, and the sequence
        /// is its sequence + 1. Without it, every release is measured.
        #[arg(long)]
        base: Option<PathBuf>,
        /// One folder per release tag, as `gh release download` writes them.
        /// With --base, only the new releases.
        #[arg(long, required_unless_present = "base")]
        releases: Option<PathBuf>,
        /// Higher than every catalog published before; derived with --base.
        #[arg(long, required_unless_present = "base", conflicts_with = "base")]
        sequence: Option<u64>,
        /// RFC 3339 time, such as 2027-01-31T00:00:00Z.
        #[arg(long)]
        expires: String,
        /// The payload JSON to write.
        #[arg(long)]
        out: PathBuf,
        /// The notes folder: each runtime whose `<name>-<version>.txt` is
        /// there carries that note. Files for other runtimes are ignored.
        #[arg(long)]
        notes: Option<PathBuf>,
        /// The app's own release folder, named by its tag v<X.Y.Z> and
        /// outside --releases, as `gh release download v<X.Y.Z> -D <dir>`
        /// writes it: its deb becomes the signed `app` entry, with the
        /// required notes file ck-dev-<X.Y.Z>.txt from --notes. Pass it to
        /// every build after an app release to carry the entry; leaving it
        /// out drops the entry. With --base, the entry of a newer app
        /// release; leaving it out carries the base's entry.
        #[arg(long, requires = "notes")]
        app: Option<PathBuf>,
        /// A base release to leave out, by its tag <name>-<version>.
        #[arg(long, value_name = "NAME-VERSION", requires = "base")]
        drop: Vec<String>,
        /// Leave out the base's app entry.
        #[arg(long, requires = "base", conflicts_with = "app")]
        drop_app: bool,
    },
}

#[derive(Subcommand)]
enum NotesCommand {
    /// Check every file: README.md, or `<name>-<version>.txt` with a valid
    /// note. Any other entry is refused.
    Check {
        /// The notes folder [default: catalog/notes in this repository].
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AssetsCommand {
    /// Check that every artifact in the payload matches a downloaded file.
    Verify {
        /// The payload, as `payload build` wrote it.
        #[arg(long)]
        payload: PathBuf,
        /// The served catalog envelope `payload build --base` built on:
        /// entries equal to its own are carried and need no file.
        #[arg(long)]
        base: Option<PathBuf>,
        /// One folder per release tag, as `gh release download` writes them.
        #[arg(long, required_unless_present = "base")]
        releases: Option<PathBuf>,
        /// The app's release folder `payload build --app` read; required
        /// exactly when the payload has an `app` entry that is not the
        /// base's.
        #[arg(long)]
        app: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum VersionCommand {
    /// Print the next dated version, <upstream>-<YYYYMMDD>-<NN> (UTC).
    Next {
        #[arg(value_parser = parse_name)]
        name: RuntimeName,
        /// The line: the PHP minor line, such as 8.5, or the Node major,
        /// such as 22 (both required); for postgresql the major, checked
        /// against build/postgresql/version (optional).
        line: Option<String>,
        /// The payload whose versions count [default: catalog/payload-v1.json].
        #[arg(long)]
        catalog: Option<PathBuf>,
        /// The lock file, for php [default: catalog/sources.lock.json].
        #[arg(long)]
        lock: Option<PathBuf>,
        /// The PHP lines, for php [default: catalog/php-lines.json].
        #[arg(long)]
        manifest: Option<PathBuf>,
    },
    /// Check that a version may be released: one the app can order, newer
    /// than the catalog's, dated no later than tomorrow (UTC), dated only
    /// once the catalog offers an app that reads it, and for php of a line
    /// that names its security patches once php.net's support ended.
    Check {
        #[arg(value_parser = parse_name)]
        name: RuntimeName,
        #[arg(value_parser = parse_version)]
        version: RuntimeVersion,
        /// The payload to check against [default: catalog/payload-v1.json].
        #[arg(long)]
        catalog: Option<PathBuf>,
        /// The PHP lines, for php [default: catalog/php-lines.json].
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// A restore of a released version: only the orderable and
        /// dated-build checks.
        #[arg(long)]
        restore: bool,
    },
}

#[derive(Subcommand)]
enum KeyCommand {
    /// Print the public key and its id, and whether this build trusts it.
    Check {
        /// The unencrypted key PEM: `-` for stdin, or a mode-0600 file.
        #[arg(long, value_parser = KeySource::parse)]
        key: KeySource,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(error) = check_usage(&cli.command) {
        error.exit();
    }
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ck-release: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The usage rules clap cannot state: `version next` needs a line for php
/// and node, takes one for postgresql and for no other name, and `payload build --drop`/`--drop-app` need
/// `--base` (clap waives a `requires` whose target conflicts with a given
/// argument, and `--sequence` conflicts with `--base`). Exit code 2, as for
/// clap's own usage errors.
fn check_usage(command: &Command) -> std::result::Result<(), clap::Error> {
    if let Command::Payload {
        command:
            PayloadCommand::Build {
                base: None,
                drop,
                drop_app,
                ..
            },
    } = command
        && (!drop.is_empty() || *drop_app)
    {
        return Err(Cli::command().error(
            ErrorKind::MissingRequiredArgument,
            "--drop and --drop-app name entries of a base catalog: pass --base",
        ));
    }
    let Command::Version {
        command: VersionCommand::Next { name, line, .. },
    } = command
    else {
        return Ok(());
    };
    match (version::line_rule(name), line) {
        (LineRule::Required, None) => Err(Cli::command().error(
            ErrorKind::MissingRequiredArgument,
            if name.as_str() == "php" {
                "`version next php` needs the PHP line, such as `version next php 8.5`"
            } else {
                "`version next node` needs the Node major, such as `version next node 22`"
            },
        )),
        (LineRule::Refused, Some(line)) => Err(Cli::command().error(
            ErrorKind::ArgumentConflict,
            format!(
                "`version next {name}` takes no line ({line:?}): only php, node and postgresql \
                 have lines"
            ),
        )),
        _ => Ok(()),
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Lock { files, command } => {
            let lock_path = files.lock.unwrap_or_else(default_lock_path);
            let manifest_path = files.manifest.unwrap_or_else(default_manifest_path);
            let mut inputs = Inputs::load(&lock_path, &manifest_path)?;
            match command {
                LockCommand::Check { release } => {
                    // A warning, not a failure: only a release is refused.
                    let today = OffsetDateTime::now_utc().date();
                    inputs.manifest.check_lines_on(&release, today)?;
                    for warning in inputs.manifest.security_warnings(today) {
                        eprintln!("ck-release: warning: {warning}");
                    }
                    print(&format!(
                        "ok: {} pins, {} PHP lines\n",
                        inputs.lock.entries.len(),
                        inputs.manifest.lines.len()
                    ))
                }
                LockCommand::Export { stack, line } => {
                    let entries = match (stack, line) {
                        (Some(stack), _) => inputs.stack_entries(stack)?,
                        (None, Some(line)) => vec![inputs.php_entry(&line)?],
                        (None, None) => inputs.lock.entries.iter().collect(),
                    };
                    let text: String = entries.iter().map(|entry| entry.export_line()).collect();
                    print(&text)
                }
                LockCommand::Set {
                    name,
                    version,
                    url,
                    sha256,
                    size,
                    license,
                    signature,
                    patch_sha256,
                } => {
                    inputs.set(LockEntry {
                        name,
                        version,
                        url,
                        sha256,
                        size,
                        license,
                        signature,
                        patch_sha256,
                    })?;
                    inputs.lock.save(&lock_path)
                }
                LockCommand::Remove { name, version } => {
                    inputs.remove(&name, &version)?;
                    inputs.lock.save(&lock_path)
                }
                LockCommand::Line {
                    line,
                    without_patches_pin,
                } => {
                    let info = if without_patches_pin {
                        inputs.line_info_without_patches_pin(&line)?
                    } else {
                        inputs.line_info(&line)?
                    };
                    print(&info.export())
                }
            }
        }
        Command::Pack {
            root,
            out,
            descriptor,
            name,
            version,
            os,
            cpu,
            license,
        } => {
            let spec = PackSpec {
                name,
                version,
                platform: Platform { os, arch: cpu },
                license,
            };
            pack::pack(&root, &out, &spec)?.write(&descriptor)
        }
        Command::Payload {
            command:
                PayloadCommand::Build {
                    base,
                    releases,
                    sequence,
                    expires,
                    out,
                    notes,
                    app,
                    drop,
                    drop_app,
                },
        } => {
            let prefix = release_prefix()?;
            let expires = payload::parse_expires(&expires)?;
            let policy = TransportPolicy::current(Profile::Standard);
            let Some(base) = base else {
                let (Some(releases), Some(sequence)) = (releases, sequence) else {
                    return Err(Error::Invalid(
                        "`--releases` and `--sequence` are required without `--base`".to_owned(),
                    ));
                };
                let spec = PayloadSpec {
                    prefix,
                    sequence,
                    expires,
                    notes: notes.as_deref(),
                };
                return payload::write(
                    &payload::build(&releases, app.as_deref(), &spec, &policy)?,
                    &out,
                );
            };
            let base = base::load(&base, &Trust::release()?, SystemTime::now())?;
            let sequence = base.sequence.checked_add(1).ok_or_else(|| {
                Error::Invalid(format!(
                    "the base catalog's sequence {} is the last one",
                    base.sequence
                ))
            })?;
            let spec = PayloadSpec {
                prefix,
                sequence,
                expires,
                notes: notes.as_deref(),
            };
            let app = match (drop_app, app.as_deref()) {
                (true, _) => AppChange::Drop,
                (false, Some(dir)) => AppChange::New(dir),
                (false, None) => AppChange::Keep,
            };
            let change = Change {
                releases: releases.as_deref(),
                drop: &drop,
                app,
            };
            let built = payload::build_on(&base, &change, &spec, &policy)?;
            payload::write(&built, &out)?;
            let carried = built
                .runtimes
                .iter()
                .filter(|runtime| base.payload.runtimes.contains(runtime))
                .count();
            print(&format!(
                "sequence\t{}\ncarried\t{carried}\nnew\t{}\n",
                built.sequence,
                built.runtimes.len() - carried
            ))
        }
        Command::Notes {
            command: NotesCommand::Check { dir },
        } => {
            let dir = dir.unwrap_or_else(notes::default_dir);
            let count = notes::check_dir(&dir)?;
            print(&format!("ok: {count} notes files\n"))
        }
        Command::Assets {
            command:
                AssetsCommand::Verify {
                    payload,
                    base,
                    releases,
                    app,
                },
        } => {
            let base = base
                .map(|path| base::load(&path, &Trust::release()?, SystemTime::now()))
                .transpose()?;
            let files = Files {
                releases: releases.as_deref(),
                app: app.as_deref(),
                base: base.as_ref(),
            };
            let report = assets::verify(&payload, &files)?;
            match &base {
                Some(base) => print(&format!(
                    "ok: {} artifacts match the release files, {} carried from the base catalog \
                     (sequence {})\n",
                    report.matched, report.carried, base.sequence
                )),
                None => print(&format!(
                    "ok: {} artifacts match the release files\n",
                    report.matched
                )),
            }
        }
        Command::Sign {
            payload,
            key,
            out,
            previous,
            first: _,
        } => {
            // Before the key is read: a CI run never gets that far.
            key::refuse_in_ci(|name| env::var_os(name))?;
            // No `--key` means the owner's default key A (D28).
            let key = key.unwrap_or_else(|| KeySource::File(key::default_path()));
            let secret = key::load(&key)?;
            let previous = previous
                .as_deref()
                .map_or(Previous::First, Previous::Envelope);
            let request = SignRequest {
                payload: &payload,
                out: &out,
                previous,
            };
            let summary = sign::sign(&request, &secret, &Trust::release()?, SystemTime::now())?;
            print(&summary.render()?)
        }
        Command::Verify { envelope, payload } => {
            let summary = sign::verify(
                &envelope,
                payload.as_deref(),
                &Trust::release()?,
                SystemTime::now(),
            )?;
            print(&summary.render()?)
        }
        Command::Key {
            command: KeyCommand::Check { key },
        } => {
            key::refuse_in_ci(|name| env::var_os(name))?;
            let secret = key::load(&key)?;
            print(&key::check(&secret, &Trust::release()?).render())
        }
        Command::Version {
            command:
                VersionCommand::Next {
                    name,
                    line,
                    catalog,
                    lock,
                    manifest,
                },
        } => {
            let (_, catalog) =
                payload::read(&catalog.unwrap_or_else(version::default_catalog_path))?;
            let today = OffsetDateTime::now_utc().date();
            let (upstream, current) = match (name.as_str() == "php", line) {
                (true, Some(line)) => {
                    let inputs = Inputs::load(
                        &lock.unwrap_or_else(default_lock_path),
                        &manifest.unwrap_or_else(default_manifest_path),
                    )?;
                    let info = inputs.line_info(&line)?;
                    info.line.validate_on(today)?;
                    (info.php.version.as_str().to_owned(), info.version)
                }
                // `check_usage` refuses php without a line before `run`.
                (true, None) => {
                    return Err(Error::Invalid(
                        "`version next php` needs the PHP line".to_owned(),
                    ));
                }
                (false, line) => version::release_version(&name, line.as_deref())?,
            };
            let next = version::next(&name, &upstream, Some(&current), &catalog, today)?;
            print(&format!("{next}\n"))
        }
        Command::Version {
            command:
                VersionCommand::Check {
                    name,
                    version,
                    catalog,
                    manifest,
                    restore,
                },
        } => {
            let (_, catalog) =
                payload::read(&catalog.unwrap_or_else(version::default_catalog_path))?;
            version::check_version_orderable(&name, &version)?;
            if !restore {
                version::check_newer(&name, &version, &catalog)?;
                let today = OffsetDateTime::now_utc().date();
                version::check_not_future(&name, &version, today)?;
                if name.as_str() == "php" {
                    Manifest::load(&manifest.unwrap_or_else(default_manifest_path))?
                        .check_release_on(version.as_str(), today)?;
                }
            }
            version::check_dated_ready(&name, &version, &catalog)?;
            print(&format!("ok: {name} {version} may be released\n"))
        }
    }
}

/// Writes all of `text` to stdout, so a closed pipe is an error, not a panic.
fn print(text: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|error| Error::Invalid(format!("cannot write to stdout: {error}")))
}

fn parse_name(text: &str) -> Result<RuntimeName> {
    Ok(RuntimeName::new(text)?)
}

fn parse_version(text: &str) -> Result<RuntimeVersion> {
    Ok(RuntimeVersion::new(text)?)
}

fn parse_sha256(text: &str) -> Result<Sha256Digest> {
    Ok(Sha256Digest::from_hex(text)?)
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    #[test]
    fn the_cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn payload_build_takes_the_app_release_only_with_the_notes_folder() {
        let build = |extra: &[&str]| {
            let mut args = vec![
                "ck-release",
                "payload",
                "build",
                "--releases",
                "r",
                "--sequence",
                "11",
                "--expires",
                "2027-03-01T00:00:00Z",
                "--out",
                "p.json",
                "--app",
                "app/v0.3.0",
            ];
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
        };
        match build(&["--notes", "catalog/notes"]).unwrap().command {
            Command::Payload {
                command: PayloadCommand::Build { app, notes, .. },
            } => assert_eq!(
                (app, notes),
                (
                    Some(PathBuf::from("app/v0.3.0")),
                    Some(PathBuf::from("catalog/notes"))
                )
            ),
            _ => panic!("not payload build"),
        }
        let error = build(&[]).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }

    fn parse(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from([&["ck-release"][..], args].concat())
    }

    #[test]
    fn payload_build_and_assets_verify_take_a_base_in_place_of_releases_and_a_sequence() {
        let build = |extra: &[&str]| {
            let base = [
                "payload",
                "build",
                "--expires",
                "2027-03-01T00:00:00Z",
                "--out",
                "p.json",
            ];
            let cli = parse(&[&base[..], extra].concat())?;
            check_usage(&cli.command).map(|()| cli)
        };
        for (case, extra) in [
            ("full", &["--releases", "r", "--sequence", "11"][..]),
            ("on a base", &["--base", "c.json"][..]),
            (
                "new releases and drops on a base",
                &[
                    "--base",
                    "c.json",
                    "--releases",
                    "r",
                    "--drop",
                    "php-8.5.13-ck1",
                    "--drop-app",
                ][..],
            ),
            (
                "a new app on a base",
                &["--base", "c.json", "--app", "app/v1.0.0", "--notes", "n"][..],
            ),
        ] {
            if let Err(error) = build(extra) {
                panic!("{case}: {error}");
            }
        }
        match build(&["--base", "c.json", "--drop", "a-1", "--drop", "b-2"])
            .unwrap()
            .command
        {
            Command::Payload {
                command:
                    PayloadCommand::Build {
                        drop,
                        drop_app,
                        sequence,
                        releases,
                        ..
                    },
            } => assert_eq!(
                (drop, drop_app, sequence, releases),
                (vec!["a-1".to_owned(), "b-2".to_owned()], false, None, None)
            ),
            _ => panic!("not payload build"),
        }
        for (case, extra, kind) in [
            (
                "no releases",
                &["--sequence", "11"][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "no sequence",
                &["--releases", "r"][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "a sequence beside a base",
                &["--base", "c.json", "--sequence", "14"][..],
                ErrorKind::ArgumentConflict,
            ),
            (
                "--drop without a base",
                &[
                    "--releases",
                    "r",
                    "--sequence",
                    "11",
                    "--drop",
                    "php-8.5.13-ck1",
                ][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "--drop-app without a base",
                &["--releases", "r", "--sequence", "11", "--drop-app"][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "--drop-app beside --app",
                &[
                    "--base",
                    "c.json",
                    "--drop-app",
                    "--app",
                    "app/v1.0.0",
                    "--notes",
                    "n",
                ][..],
                ErrorKind::ArgumentConflict,
            ),
        ] {
            let error = build(extra).err().unwrap_or_else(|| panic!("{case}"));
            assert_eq!(error.kind(), kind, "{case}");
        }

        let verify = |extra: &[&str]| {
            parse(&[&["assets", "verify", "--payload", "p.json"][..], extra].concat())
        };
        assert!(verify(&["--base", "c.json"]).is_ok());
        assert!(verify(&["--releases", "r"]).is_ok());
        assert_eq!(
            verify(&[]).err().unwrap().kind(),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn lock_check_takes_the_lines_to_release() {
        let check = |extra: &[&str]| {
            parse(&[&["lock", "check"][..], extra].concat()).map(|cli| match cli.command {
                Command::Lock {
                    command: LockCommand::Check { release },
                    ..
                } => release,
                _ => panic!("not lock check"),
            })
        };
        assert_eq!(check(&[]).unwrap(), Vec::<String>::new());
        assert_eq!(check(&["--release", "8.4", "8.5"]).unwrap(), ["8.4", "8.5"]);
        assert!(check(&["--release"]).is_err());
    }

    #[test]
    fn lock_set_takes_a_patch_sha256() {
        let set = |extra: &[&str]| {
            let commit = "1".repeat(40);
            let version = format!("8.1.34+{commit}");
            let url =
                format!("https://github.com/remicollet/php-src-security/archive/{commit}.tar.gz");
            let sha = "a".repeat(64);
            let args = [
                "lock",
                "set",
                "php-patches",
                version.as_str(),
                "--url",
                url.as_str(),
                "--sha256",
                sha.as_str(),
                "--size",
                "1",
                "--license",
                "PHP-3.01",
                "--signature",
                "none",
            ];
            parse(&[&args[..], extra].concat()).map(|cli| match cli.command {
                Command::Lock {
                    command: LockCommand::Set { patch_sha256, .. },
                    ..
                } => patch_sha256.map(|digest| digest.to_string()),
                _ => panic!("not lock set"),
            })
        };
        let patch = "b".repeat(64);
        assert_eq!(set(&["--patch-sha256", &patch]).unwrap(), Some(patch));
        assert_eq!(set(&[]).unwrap(), None);
        let upper = "B".repeat(64);
        let error = set(&["--patch-sha256", &upper]).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::ValueValidation);
    }

    #[test]
    fn version_next_takes_a_line_for_php_node_and_postgresql_and_version_check_a_restore_switch() {
        let next = |extra: &[&str]| {
            let cli = parse(&[&["version", "next"][..], extra].concat()).unwrap();
            check_usage(&cli.command)
        };
        for extra in [
            &["php", "8.5"][..],
            &["nginx", "--catalog", "p.json"][..],
            &["node", "22"][..],
            &["postgresql"][..],
            &["postgresql", "18"][..],
        ] {
            assert!(next(extra).is_ok(), "{extra:?}");
        }
        for (case, extra, kind) in [
            (
                "php without a line",
                &["php"][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "node without its major",
                &["node"][..],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                "nginx with a line",
                &["nginx", "8.5"][..],
                ErrorKind::ArgumentConflict,
            ),
        ] {
            let error = next(extra).err().unwrap_or_else(|| panic!("{case}"));
            assert_eq!((error.kind(), error.exit_code()), (kind, 2), "{case}");
        }

        match parse(&["version", "check", "php", "8.5.13-20261227-01", "--restore"])
            .unwrap()
            .command
        {
            Command::Version {
                command:
                    VersionCommand::Check {
                        name,
                        version,
                        catalog,
                        manifest,
                        restore,
                    },
            } => assert_eq!(
                (name.as_str(), version.as_str(), catalog, manifest, restore),
                ("php", "8.5.13-20261227-01", None, None, true)
            ),
            _ => panic!("not version check"),
        }
        let error = parse(&["version", "check", "php", "8.5..13"])
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::ValueValidation);
    }

    #[test]
    fn sign_takes_exactly_one_of_previous_and_first_and_reads_dash_as_stdin() {
        let sign = |extra: &[&str]| {
            let mut args = vec![
                "ck-release",
                "sign",
                "--payload",
                "p.json",
                "--key",
                "-",
                "--out",
                "c.json",
            ];
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
        };
        match sign(&["--first"]).unwrap().command {
            Command::Sign {
                key,
                previous,
                first,
                ..
            } => assert_eq!((key, previous, first), (Some(KeySource::Stdin), None, true)),
            _ => panic!("not sign"),
        }
        assert!(sign(&["--previous", "c.json"]).is_ok());
        // Without `--key`, the owner's default key A is read (D28).
        let default = Cli::try_parse_from([
            "ck-release",
            "sign",
            "--payload",
            "p.json",
            "--out",
            "c.json",
            "--first",
        ])
        .unwrap();
        match default.command {
            Command::Sign { key, .. } => assert_eq!(key, None),
            _ => panic!("not sign"),
        }
        for (case, extra, kind) in [
            ("neither", &[][..], ErrorKind::MissingRequiredArgument),
            (
                "both",
                &["--first", "--previous", "c.json"][..],
                ErrorKind::ArgumentConflict,
            ),
        ] {
            let error = sign(extra).err().unwrap_or_else(|| panic!("{case}"));
            assert_eq!(error.kind(), kind, "{case}");
            assert_eq!(error.exit_code(), 2, "{case}");
        }
    }
}
