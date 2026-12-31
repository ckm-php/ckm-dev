//! The hosts file: one marked block, merged exactly, elevated only when it
//! is out of date (round 23).
//!
//! Everything here is pure about the hosts file except [`apply`] — the
//! validating helper the elevated process runs —, [`sync`] — the
//! explicit action that writes the block and launches that helper — and
//! [`remove_from`] — the package removal's root step, which only takes our
//! block out (`ck-desktop pkg-prerm`, on `apt remove`). None is ever run
//! by a test or an agent against the real `/etc/hosts`: [`apply`] and
//! [`remove_from`] take the hosts path as an argument, so their tests use a
//! private fixture, and [`sync`]'s elevation and the package removal are
//! the owner's acceptance.
//! [`plan`] is [`apply`]'s validation alone, over bytes already read, so a
//! helper that writes more than the hosts file can check everything before
//! it writes anything.
//!
//! The contract every future round keeps:
//!
//! - CK Dev's hosts lines live only inside the markers, and only a sync
//!   the user asked for writes them. Nothing at service start, nothing in
//!   the background, never a prompt the user did not trigger. The one
//!   other write is the package removal, which only takes the block out.
//! - Every foreign line survives byte-for-byte, before, after, and in
//!   place of our block's old position.
//! - The block is ours top to bottom: a foreign line someone plants
//!   between the markers does not survive a sync.
//!
//! One recorded window, not half-fixed: between a helper's read of the
//! hosts file and its atomic rename (for the combined setup helper, that
//! span includes the CA check), another process (a DHCP client, a VPN)
//! may edit the file, and our rename then replaces that edit. The
//! write itself is always whole; only a concurrent *foreign* edit can be
//! lost, and `/etc/hosts` has no lock convention any tool honors, so the
//! window is documented rather than papered over.

use std::process::{Command, Stdio};
use std::{fs, io, path::Path, path::PathBuf};

use crate::error::{Error, Result, escape_untrusted};
use crate::layout;
use crate::paths::Paths;
use crate::site::{self, Site};

/// The line our block starts with. Exact: anything else is a foreign line.
pub const BEGIN_MARKER: &str = "# ck-dev sites BEGIN";

/// The line our block ends with. Exact: anything else is a foreign line.
pub const END_MARKER: &str = "# ck-dev sites END";

/// The hosts file the elevated helper writes. Linux only so far (D26);
/// the pure merge and the validation work on every OS.
#[cfg(target_os = "linux")]
pub const HOSTS_FILE: &str = "/etc/hosts";

/// The block exactly as it appears inside the markers, rendered from the
/// site list alone: sorted domains, one `127.0.0.1` line each, ending with
/// a newline after the end marker. No sites, no block at all.
pub fn render_block(sites: &[Site]) -> String {
    let mut domains: Vec<String> = sites.iter().map(|site| site.domain()).collect();
    domains.sort();
    domains.dedup();
    if domains.is_empty() {
        return String::new();
    }
    let mut block = String::new();
    block.push_str(BEGIN_MARKER);
    block.push('\n');
    block.push_str("# Everything between these markers is CK Dev's and is\n");
    block.push_str("# replaced on every sync; everything outside them is left alone.\n");
    for domain in &domains {
        block.push_str("127.0.0.1 ");
        block.push_str(domain);
        block.push('\n');
    }
    block.push_str(END_MARKER);
    block.push('\n');
    block
}

/// Replaces our block in `hosts` with `block`, byte-exactly.
///
/// Without markers the block is appended after every foreign line (one
/// blank line keeps it readable). With markers our whole block, and only
/// it, is replaced — removed entirely when `block` is empty. A half or
/// duplicated block is refused rather than guessed at: the file names
/// itself broken, and the fix is by hand.
pub fn merge_block(hosts: &str, block: &str) -> Result<String> {
    let begins = marker_offsets(hosts, BEGIN_MARKER);
    let ends = marker_offsets(hosts, END_MARKER);
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => {
            if block.is_empty() {
                return Ok(hosts.to_owned());
            }
            if hosts.is_empty() {
                return Ok(block.to_owned());
            }
            if hosts.ends_with('\n') {
                Ok(format!("{hosts}{block}"))
            } else {
                Ok(format!("{hosts}\n{block}"))
            }
        }
        ([begin], [end]) => {
            let (begin, end) = (*begin, *end);
            // The suffix starts after the end marker's own line, whatever
            // terminated it (`\n` or `\r\n`, or nothing at the end of the
            // file); the block brings its own terminator, so the marker's
            // never kept.
            let after_end = hosts[end..]
                .find('\n')
                .map(|newline| end + newline + 1)
                .unwrap_or(hosts.len());
            if begin > after_end {
                return Err(Error::Internal(
                    "the hosts file's ck-dev block is broken: the END marker comes before \
                     the BEGIN marker; fix or remove the markers by hand"
                        .to_owned(),
                ));
            }
            Ok(format!(
                "{}{}{}",
                &hosts[..begin],
                block,
                &hosts[after_end..]
            ))
        }
        _ => Err(Error::Internal(
            "the hosts file holds more than one ck-dev block, or only half of one; \
             fix or remove the markers by hand"
                .to_owned(),
        )),
    }
}

/// `hosts` without our block, under [`merge_block`]'s marker rules:
/// `Ok(None)` when there is no block, so nothing is to be written. A half,
/// duplicated or swapped block is refused and left for the owner to fix.
pub fn remove_block(hosts: &str) -> Result<Option<String>> {
    let merged = merge_block(hosts, "")?;
    if merged != hosts {
        return Ok(Some(merged));
    }
    if marker_offsets(hosts, BEGIN_MARKER).is_empty()
        && marker_offsets(hosts, END_MARKER).is_empty()
    {
        return Ok(None);
    }
    // Markers that remove nothing stand in the wrong order (an END line
    // straight before the BEGIN line): not a block, never guessed at.
    Err(Error::Internal(
        "the hosts file's ck-dev markers are out of order; fix or remove them by hand".to_owned(),
    ))
}

/// The root-side removal at package removal (`ck-desktop pkg-prerm`): reads
/// `hosts` once, takes our block out with [`remove_block`] and writes the
/// rest with [`write_hosts_atomic`]. Returns whether a block was removed;
/// no block means no write, and a malformed block is left untouched.
pub fn remove_from(hosts: &Path) -> Result<bool> {
    let current = fs::read(hosts).map_err(|e| Error::io("read", hosts, e))?;
    let current = utf8(&current, hosts)?;
    match remove_block(current)? {
        Some(rest) => {
            write_hosts_atomic(hosts, &rest)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// What a sync would find in the hosts file, for `ck hosts status` and the
/// app's notice. A malformed block is not current: the next sync refuses
/// it with the reason instead of writing over a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostsStatus {
    /// The hosts file holds exactly the block the sites spell.
    Current,
    /// No block yet, a stale block, or a broken one.
    NeedsSync,
}

/// Whether the hosts file already holds exactly the block the sites spell.
pub fn status(sites: &[Site], hosts: &str) -> HostsStatus {
    let block = render_block(sites);
    match merge_block(hosts, &block) {
        Ok(merged) if merged == hosts => HostsStatus::Current,
        _ => HostsStatus::NeedsSync,
    }
}

/// `<data>/config/hosts-block.txt`: what a sync writes and the elevated
/// helper re-checks against the store.
pub fn block_file(paths: &Paths) -> PathBuf {
    paths.config_dir().join("hosts-block.txt")
}

/// The outcome of one [`sync`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncSummary {
    /// The hosts file already held the block; nothing was launched.
    AlreadyCurrent,
    /// The block differs, so the elevated helper ran.
    Elevated,
}

/// The explicit action behind `ck hosts sync` and the app's Sync button
/// (round 23, checkpoint 4): render the block from the store, write it for
/// the helper to re-check, and only when the hosts file would actually
/// change, launch the helper elevated. Never at service start, never in
/// the background.
pub fn sync(paths: &Paths, hosts: &Path) -> Result<SyncSummary> {
    let sites = site::load(paths)?;
    let block = render_block(&sites);
    // The data folder is created if this is the profile's first write, so
    // a sync works before any supervisor start.
    layout::ensure_private_dir(&paths.data)?;
    layout::ensure_private_dir(&paths.config_dir())?;
    let block_path = block_file(paths);
    layout::write_atomic(&block_path, block.as_bytes())?;

    let current = fs::read_to_string(hosts).map_err(|e| Error::io("read", hosts, e))?;
    let merged = merge_block(&current, &block)?;
    if merged == current {
        return Ok(SyncSummary::AlreadyCurrent);
    }

    let exe = program_path()?;
    let rendered = block_path.display().to_string();
    let store = site::store_path(paths).display().to_string();
    launch(
        &exe,
        &["hosts-apply", "--rendered", &rendered, "--sites", &store],
    )?;
    Ok(SyncSummary::Elevated)
}

/// The outcome of one [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplySummary {
    /// The hosts file changed.
    Applied,
    /// It already held the block; nothing was written.
    AlreadyCurrent,
}

/// The most a root helper reads from one named file
/// ([`read_helper_input`]).
pub const MAX_HELPER_INPUT: u64 = 1024 * 1024;

/// Reads one file an elevated helper's command line named (the rendered
/// block, the site store, the CA), as root: an absolute path to a regular
/// file of at most [`MAX_HELPER_INPUT`] bytes, opened without following a
/// symbolic link as its last component and, on Unix, without waiting on a
/// FIFO or device; what was opened is checked, not the path. A link in a
/// folder above the file is still followed: the files are the user's own,
/// and whatever is read must still pass the helper's own checks before
/// anything is written.
pub fn read_helper_input(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let refuse = |why: &str| Error::Internal(format!("{} is refused: {why}", path.display()));
    if !path.is_absolute() {
        return Err(refuse("it is not an absolute path"));
    }
    let Some((file, len)) = layout::open_regular_no_follow(path)? else {
        return Err(Error::io(
            "open",
            path,
            io::Error::from(io::ErrorKind::NotFound),
        ));
    };
    if len > MAX_HELPER_INPUT {
        return Err(refuse("it is larger than 1 MiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_HELPER_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("read", path, e))?;
    if bytes.len() as u64 > MAX_HELPER_INPUT {
        return Err(refuse("it is larger than 1 MiB"));
    }
    Ok(bytes)
}

/// The root-side half of a sync, run by the elevated helper: reads the
/// rendered block and the site store through [`read_helper_input`] and the
/// hosts file, once each, then [`plan`], then the write.
pub fn apply(rendered: &Path, sites: &Path, hosts: &Path) -> Result<ApplySummary> {
    let store = read_helper_input(sites)?;
    let block = read_helper_input(rendered)?;
    let current = fs::read(hosts).map_err(|e| Error::io("read", hosts, e))?;
    match plan(&block, rendered, &store, sites, &current, hosts)? {
        HostsPlan::AlreadyCurrent => Ok(ApplySummary::AlreadyCurrent),
        HostsPlan::Write(merged) => {
            write_hosts_atomic(hosts, &merged)?;
            Ok(ApplySummary::Applied)
        }
    }
}

/// What the hosts file must become, decided before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostsPlan {
    /// The hosts file must become exactly this text.
    Write(String),
    /// It already holds the block; nothing is to be written.
    AlreadyCurrent,
}

/// The validation half of [`apply`], over bytes the caller read once; the
/// paths only name the files in messages, nothing is opened here.
///
/// The site store is parsed and the block rendered again from it, so the
/// rendered file cannot say anything the store does not: a stale,
/// truncated or hand-edited block is refused, not merged. Then the block
/// is merged into the hosts text, and nothing outside the markers can
/// change. The web roots are not checked: the helper runs as root, where
/// the user's folders are not its to inspect, and only the domains ever
/// reach the hosts file. Text that is not UTF-8 is refused, never
/// converted, so every foreign byte survives exactly.
pub fn plan(
    rendered: &[u8],
    rendered_path: &Path,
    store: &[u8],
    sites_path: &Path,
    hosts: &[u8],
    hosts_path: &Path,
) -> Result<HostsPlan> {
    let list = site::parse(store, sites_path)?;
    let expected = render_block(&list);

    let actual = utf8(rendered, rendered_path)?;
    if actual != expected {
        return Err(Error::Internal(format!(
            "{} does not match {} (the rendered block is stale; run the sync again)",
            rendered_path.display(),
            sites_path.display()
        )));
    }

    let current = utf8(hosts, hosts_path)?;
    let merged = merge_block(current, &expected)?;
    if merged == current {
        return Ok(HostsPlan::AlreadyCurrent);
    }
    Ok(HostsPlan::Write(merged))
}

/// The bytes as text, refused with the same error a text read would give.
fn utf8<'a>(bytes: &'a [u8], path: &Path) -> Result<&'a str> {
    std::str::from_utf8(bytes).map_err(|e| {
        Error::io(
            "read",
            path,
            io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
        )
    })
}

/// Writes the hosts file the way the system expects it: a hidden
/// temporary file in the same folder, created fresh under a random name
/// (never an existing file or link someone left there), flushed to disk,
/// the original mode kept, then a rename, and the folder flushed so the
/// rename reaches the disk too. A crash never leaves half a file, and the
/// mode never changes under the system's hands. `layout::write_atomic` is
/// not used because the hosts file is world-readable by design, not
/// private like the data folder.
pub(crate) fn write_hosts_atomic(hosts: &Path, contents: &str) -> Result<()> {
    use std::fs::File;

    let dir = hosts
        .parent()
        .ok_or_else(|| Error::Internal(format!("{} has no parent folder", hosts.display())))?;
    let name = hosts
        .file_name()
        .ok_or_else(|| Error::Internal(format!("{} is not a file name", hosts.display())))?;
    let mode = fs::metadata(hosts)
        .map_err(|e| Error::io("read the mode of", hosts, e))?
        .permissions();
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|e| Error::Internal(format!("cannot read the OS randomness: {e}")))?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let tmp = dir.join(format!(".{}{TEMP_INFIX}{suffix}", name.to_string_lossy()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&tmp)
        .map_err(|e| Error::io("create", &tmp, e))?;
    if let Err(error) = fill_and_rename(file, &tmp, hosts, contents, mode) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    // Best effort: the folder entry too, so the rename itself survives a
    // crash. A folder that cannot be opened for this is not a failure.
    if let Ok(folder) = File::open(dir) {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// The part of the temporary file's name between the hosts file's name and
/// the random suffix.
pub(crate) const TEMP_INFIX: &str = ".ck-new.";

/// Writes `contents` into the fresh temporary file, gives it the hosts
/// file's mode and renames it over the hosts file.
fn fill_and_rename(
    mut file: fs::File,
    tmp: &Path,
    hosts: &Path,
    contents: &str,
    mode: fs::Permissions,
) -> Result<()> {
    use std::io::Write as _;

    file.write_all(contents.as_bytes())
        .map_err(|e| Error::io("write", tmp, e))?;
    file.sync_all().map_err(|e| Error::io("flush", tmp, e))?;
    fs::set_permissions(tmp, mode).map_err(|e| Error::io("set the mode of", tmp, e))?;
    fs::rename(tmp, hosts).map_err(|e| Error::io("replace", hosts, e))
}

/// How the helper is run elevated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevateTool {
    /// The desktop's polkit dialog.
    Pkexec,
    /// The terminal's password prompt.
    Sudo,
}

/// pkexec by absolute path on Linux, so no `PATH` entry picks the program
/// that asks for the password. A missing file is "not installed", as before.
#[cfg(target_os = "linux")]
pub const PKEXEC: &str = "/usr/bin/pkexec";

/// pkexec elsewhere: never installed there, so the sudo fallback runs.
#[cfg(not(target_os = "linux"))]
pub const PKEXEC: &str = "pkexec";

/// The command one elevated run uses, without spawning anything: the tests
/// pin the exact shape here, because running it would prompt the owner.
pub fn helper_command(exe: &Path, args: &[&str], tool: ElevateTool) -> Command {
    let mut command = Command::new(match tool {
        ElevateTool::Pkexec => PKEXEC,
        ElevateTool::Sudo => "sudo",
    });
    command.arg(exe).args(args);
    command
}

/// This program's own path, checked against the file on disk before it is
/// handed to an elevation tool. A reinstall while CK Dev runs replaces the
/// file the process started from; the kernel then reports the old path with
/// a ` (deleted)` suffix, `pkexec` cannot exec it, and the failure reads as
/// exit 127 — a sync bug that is really "reopen the app". This turns that
/// into the one instruction that fixes it.
pub fn program_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| Error::os("find this program's path", e))?;
    let replaced = exe.display().to_string().ends_with(" (deleted)") || !exe.exists();
    if replaced {
        return Err(Error::Internal(
            "CK Dev's program file was replaced while it was running (a reinstall); \
             quit CK Dev, open it again, and retry"
                .to_owned(),
        ));
    }
    Ok(exe)
}

/// Runs the helper elevated: pkexec first (the desktop's polkit dialog),
/// then sudo, but only when pkexec is not installed at all — a pkexec the
/// user denied is the user saying no, and asking again through sudo would
/// nag. Only the explicit sync paths call this; tests and agents never do.
pub fn launch(exe: &Path, args: &[&str]) -> Result<()> {
    launch_as(exe, args, "the hosts sync")
}

/// [`launch`] with the wording of whatever was being elevated, so a trust
/// failure never talks about the hosts file's markers. Under pkexec the
/// helper's error output is captured for the message ([`helper_failure`]);
/// the prompt itself needs only the inherited input and output. Under sudo
/// everything stays on the terminal, where the user already sees it.
pub fn launch_as(exe: &Path, args: &[&str], what: &'static str) -> Result<()> {
    let mut pkexec = helper_command(exe, args, ElevateTool::Pkexec);
    pkexec
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());
    match pkexec.output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(helper_failure(
            ElevateTool::Pkexec,
            output.status.code(),
            what,
            &output.stderr,
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match helper_command(exe, args, ElevateTool::Sudo).status() {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(helper_failure(ElevateTool::Sudo, status.code(), what, &[])),
                Err(e) => Err(Error::os("run sudo", e)),
            }
        }
        Err(e) => Err(Error::os("run pkexec", e)),
    }
}

/// The most of the helper's error output a message carries.
pub(crate) const HELPER_OUTPUT_LIMIT: usize = 400;

/// The message for an elevated run that did not succeed. pkexec exits 126
/// when the user dismissed its dialog and 127 when it could not get an
/// authorization; the helper itself exits 2 on arguments it does not
/// accept and 1 when it refused the change. Under sudo, 1 is also sudo's
/// own failure, so only the exit code is named there.
pub(crate) fn helper_failure(
    tool: ElevateTool,
    code: Option<i32>,
    what: &str,
    stderr: &[u8],
) -> Error {
    let exit = code.map_or_else(|| "a signal".to_owned(), |code| format!("exit {code}"));
    let detail = helper_output(stderr);
    let message = match (tool, code) {
        (ElevateTool::Pkexec, Some(126 | 127)) => {
            format!("{what} was canceled or not authorized, so nothing was changed ({exit})")
        }
        (ElevateTool::Pkexec, Some(2)) => {
            format!("{what} did not run: the helper did not accept its arguments ({exit}){detail}")
        }
        (ElevateTool::Pkexec, Some(1)) => {
            format!("the helper refused {what}{detail}")
        }
        (ElevateTool::Pkexec, _) => format!("pkexec did not finish {what} ({exit}){detail}"),
        (ElevateTool::Sudo, _) => format!("sudo did not finish {what} ({exit})"),
    };
    Error::Internal(message)
}

/// The helper's error output for a message: trimmed, cut to
/// [`HELPER_OUTPUT_LIMIT`] characters and escaped, after a colon; empty
/// when there was none.
fn helper_output(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let cut: String = text.chars().take(HELPER_OUTPUT_LIMIT).collect();
    let more = if cut.len() < text.len() { "…" } else { "" };
    format!(": {}{more}", escape_untrusted(&cut))
}

/// The byte offsets where a whole line of `hosts` is exactly `marker`. A
/// line-terminating `\r` is tolerated, so a file someone's editor saved
/// with CRLF endings still finds its block instead of growing a second
/// one; any other trailing byte is a foreign line and never matches.
fn marker_offsets(hosts: &str, marker: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut offset = 0;
    for line in hosts.split('\n') {
        if line.strip_suffix('\r').unwrap_or(line) == marker {
            found.push(offset);
        }
        offset += line.len() + 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    /// A profile with a real project folder, so `site::save`'s disk checks
    /// pass and the store can be written the way the sync writes it.
    fn profile() -> (TempDir, Paths) {
        let dir = TempDir::new("hosts");
        let home = dir.path().join("home");
        fs::create_dir_all(home.join("projects").join("myapp")).unwrap();
        // Created through the code's own call, so the fixture passes the
        // Windows protected-DACL check the same way it passes 0700 on
        // Unix: `write_raw` below would create it anyway.
        layout::ensure_private_dir(&dir.path().join("data")).unwrap();
        let paths = Paths {
            home,
            data: dir.path().join("data"),
            profile: Profile::Standard,
        };
        (dir, paths)
    }

    fn one_site(paths: &Paths) -> Site {
        Site {
            slug: "myapp".to_owned(),
            root: paths.home.join("projects").join("myapp"),
            php_line: "8.5".to_owned(),
            rewrite: crate::site::Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        }
    }

    fn hosts_fixture() -> String {
        "127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n".to_owned()
    }

    #[test]
    fn the_block_is_empty_without_sites() {
        assert_eq!(render_block(&[]), "");
    }

    #[test]
    fn the_block_lists_sorted_domains_between_exact_markers() {
        let (_dir, paths) = profile();
        let mut second = one_site(&paths);
        second.slug = "zulu".to_owned();
        let mut third = one_site(&paths);
        third.slug = "alpha".to_owned();
        let block = render_block(&[third.clone(), one_site(&paths), second]);
        assert_eq!(
            block,
            format!(
                "{BEGIN_MARKER}\n\
                 # Everything between these markers is CK Dev's and is\n\
                 # replaced on every sync; everything outside them is left alone.\n\
                 127.0.0.1 alpha.test\n\
                 127.0.0.1 myapp.test\n\
                 127.0.0.1 zulu.test\n\
                 {END_MARKER}\n"
            ),
            "{block}"
        );
    }

    #[test]
    fn a_block_is_appended_after_every_foreign_line() {
        let block = render_block(&[one_site(&profile().1)]);
        let hosts = hosts_fixture();
        let merged = merge_block(&hosts, &block).unwrap();
        // Exactly the block is added: no separator line, so a removal
        // later leaves exactly nothing behind.
        assert_eq!(merged, format!("{hosts}{block}"));
    }

    #[test]
    fn a_file_without_a_trailing_newline_still_gets_the_block() {
        let block = render_block(&[one_site(&profile().1)]);
        let hosts = "127.0.0.1 localhost";
        let merged = merge_block(hosts, &block).unwrap();
        assert_eq!(merged, format!("{hosts}\n{block}"));
    }

    #[test]
    fn an_empty_block_with_no_markers_changes_nothing() {
        let hosts = hosts_fixture();
        assert_eq!(merge_block(&hosts, "").unwrap(), hosts);
    }

    #[test]
    fn an_existing_block_is_replaced_in_place() {
        let (_dir, paths) = profile();
        let old = {
            let mut site = one_site(&paths);
            site.slug = "oldone".to_owned();
            render_block(&[site])
        };
        let new = render_block(&[one_site(&paths)]);
        let hosts = format!("127.0.0.1 localhost\n\n{old}# a foreign comment after our block\n");
        let merged = merge_block(&hosts, &new).unwrap();
        assert_eq!(
            merged,
            format!(
                "127.0.0.1 localhost\n\n{}# a foreign comment after our block\n",
                new
            )
        );
    }

    #[test]
    fn an_empty_block_removes_our_lines_and_ours_alone() {
        let block = render_block(&[one_site(&profile().1)]);
        let hosts = format!("127.0.0.1 localhost\n{block}# foreign tail\n");
        let merged = merge_block(&hosts, "").unwrap();
        assert_eq!(merged, "127.0.0.1 localhost\n# foreign tail\n");
    }

    #[test]
    fn a_block_only_file_becomes_empty_when_the_sites_do() {
        let block = render_block(&[one_site(&profile().1)]);
        assert_eq!(merge_block(&block, "").unwrap(), "");
    }

    #[test]
    fn the_same_block_leaves_the_file_byte_untouched() {
        let block = render_block(&[one_site(&profile().1)]);
        let hosts = format!("127.0.0.1 localhost\n\n{block}");
        let merged = merge_block(&hosts, &block).unwrap();
        assert_eq!(merged, hosts);
    }

    /// A file saved with CRLF endings still finds its block instead of
    /// growing a second one; only the terminator is tolerated, never any
    /// other trailing byte.
    #[test]
    fn crlf_terminated_markers_are_still_our_block() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        let old = render_block(std::slice::from_ref(&site)).replace('\n', "\r\n");
        let hosts = format!("127.0.0.1 localhost\r\n\r\n{old}# foreign tail\r\n");
        let new = render_block(std::slice::from_ref(&site));
        let merged = merge_block(&hosts, &new).unwrap();
        assert_eq!(
            merged,
            format!("127.0.0.1 localhost\r\n\r\n{new}# foreign tail\r\n")
        );
    }

    /// A marker with any other trailing byte is a foreign line: with no
    /// exact markers left, the block is appended. (One exact marker alone
    /// would be a half block, which the merge refuses instead.)
    #[test]
    fn a_marker_with_a_trailing_space_is_a_foreign_line() {
        let block = render_block(&[one_site(&profile().1)]);
        let hosts = format!("{BEGIN_MARKER} \n127.0.0.1 myapp.test\n{END_MARKER} \n");
        let merged = merge_block(&hosts, &block).unwrap();
        assert_eq!(merged, format!("{hosts}{block}"));
    }

    /// The merge works in byte offsets, so multi-byte text survives both
    /// directions without splitting a character.
    #[test]
    fn multi_byte_foreign_lines_are_preserved_exactly() {
        let (_dir, paths) = profile();
        let block = render_block(std::slice::from_ref(&one_site(&paths)));
        let hosts = "# Μύκονος island server\n127.0.0.1 localhost\n".to_owned();
        let merged = merge_block(&hosts, &block).unwrap();
        assert_eq!(merged, format!("{hosts}{block}"));
        let removed = merge_block(&merged, "").unwrap();
        assert_eq!(removed, hosts);
    }

    #[test]
    fn half_or_duplicated_markers_are_refused() {
        let block = render_block(&[one_site(&profile().1)]);
        for hosts in [
            format!("{BEGIN_MARKER}\n127.0.0.1 myapp.test\n"),
            format!("127.0.0.1 myapp.test\n{END_MARKER}\n"),
            format!("{block}{block}"),
            format!("{END_MARKER}\n127.0.0.1 myapp.test\n{BEGIN_MARKER}\n"),
        ] {
            assert!(
                matches!(merge_block(&hosts, &block), Err(Error::Internal(message)) if message.contains("markers")),
                "this file must be refused:\n{hosts}"
            );
        }
    }

    /// The package removal's root step: only our block goes, every foreign
    /// byte stays, a malformed block is left exactly as it is, and a file
    /// without a block is never written.
    #[test]
    fn removing_the_block_keeps_every_foreign_byte() {
        let (dir, paths) = profile();
        let block = render_block(&[one_site(&paths)]);
        let before = "127.0.0.1\tlocalhost # Μύκονος\r\n10.0.0.2 nas\n";
        let after = "\n# a foreign comment after our block\n::1 ip6-localhost\n";
        let hosts = dir.path().join("hosts");
        fs::write(&hosts, format!("{before}{block}{after}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hosts, fs::Permissions::from_mode(0o644)).unwrap();
        }

        assert!(remove_from(&hosts).unwrap());
        assert_eq!(
            fs::read(&hosts).unwrap(),
            format!("{before}{after}").as_bytes()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&hosts).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }

        // No block: no change, and nothing is written (the file is not
        // even replaced: its modification time stays).
        let stamp = fs::metadata(&hosts).unwrap().modified().unwrap();
        assert_eq!(remove_block(&format!("{before}{after}")).unwrap(), None);
        assert!(!remove_from(&hosts).unwrap());
        assert_eq!(fs::metadata(&hosts).unwrap().modified().unwrap(), stamp);

        // Malformed: half, duplicated or swapped markers are refused and
        // the file keeps every byte.
        for malformed in [
            format!("{before}{BEGIN_MARKER}\n127.0.0.1 myapp.test\n{after}"),
            format!("{before}127.0.0.1 myapp.test\n{END_MARKER}\n{after}"),
            format!("{before}{block}{block}{after}"),
            format!("{before}{END_MARKER}\n{BEGIN_MARKER}\n{after}"),
            format!("{before}{END_MARKER}\n127.0.0.1 x.test\n{BEGIN_MARKER}\n{after}"),
        ] {
            assert!(
                remove_block(&malformed).is_err(),
                "must be refused:\n{malformed}"
            );
            fs::write(&hosts, &malformed).unwrap();
            assert!(remove_from(&hosts).is_err());
            assert_eq!(fs::read_to_string(&hosts).unwrap(), malformed);
        }
    }

    #[test]
    fn status_is_current_only_for_the_exact_block() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        let block = render_block(std::slice::from_ref(&site));

        assert_eq!(
            status(
                std::slice::from_ref(&site),
                &format!("127.0.0.1 localhost\n\n{block}")
            ),
            HostsStatus::Current
        );
        assert_eq!(
            status(std::slice::from_ref(&site), &hosts_fixture()),
            HostsStatus::NeedsSync
        );
        // A stale block: the domain list changed.
        let mut other = one_site(&paths);
        other.slug = "other".to_owned();
        let stale = render_block(&[other]);
        assert_eq!(
            status(&[site], &format!("127.0.0.1 localhost\n\n{stale}")),
            HostsStatus::NeedsSync
        );
    }

    #[test]
    fn apply_merges_the_block_and_keeps_the_hosts_mode() {
        let (dir, paths) = profile();
        let sites_path = site::store_path(&paths);
        site::save(&paths, &[one_site(&paths)]).unwrap();

        // The sync's rendered file, exactly as the real sync writes it.
        let rendered = block_file(&paths);
        layout::ensure_private_dir(&paths.config_dir()).unwrap();
        layout::write_atomic(&rendered, render_block(&[one_site(&paths)]).as_bytes()).unwrap();

        // A hosts fixture in the same private folder, world-readable like
        // the real one.
        let hosts = dir.path().join("hosts");
        fs::write(&hosts, hosts_fixture()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hosts, fs::Permissions::from_mode(0o644)).unwrap();
        }

        assert_eq!(
            apply(&rendered, &sites_path, &hosts).unwrap(),
            ApplySummary::Applied
        );
        let contents = fs::read_to_string(&hosts).unwrap();
        assert!(
            contents.starts_with(&hosts_fixture()),
            "the foreign lines changed"
        );
        assert!(contents.contains("127.0.0.1 myapp.test"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&hosts).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
        // The second run changes nothing and writes nothing.
        assert_eq!(
            apply(&rendered, &sites_path, &hosts).unwrap(),
            ApplySummary::AlreadyCurrent
        );
    }

    #[test]
    fn apply_removes_the_block_when_the_last_site_is_gone() {
        let (dir, paths) = profile();
        let sites_path = site::store_path(&paths);
        site::save(&paths, &[]).unwrap();
        let rendered = block_file(&paths);
        layout::ensure_private_dir(&paths.config_dir()).unwrap();
        layout::write_atomic(&rendered, b"").unwrap();

        let hosts = dir.path().join("hosts");
        let old_block = render_block(&[one_site(&paths)]);
        // The state a previous insert left: the block right after the
        // foreign lines, nothing else.
        fs::write(&hosts, format!("127.0.0.1 localhost\n{old_block}")).unwrap();
        apply(&rendered, &sites_path, &hosts).unwrap();
        assert_eq!(fs::read_to_string(&hosts).unwrap(), "127.0.0.1 localhost\n");
    }

    #[test]
    fn apply_refuses_a_rendered_file_the_store_does_not_spell() {
        let (dir, paths) = profile();
        let sites_path = site::store_path(&paths);
        site::save(&paths, &[one_site(&paths)]).unwrap();
        let rendered = dir.path().join("stale-block");
        fs::write(
            &rendered,
            format!("{BEGIN_MARKER}\n127.0.0.1 planted.test\n{END_MARKER}\n"),
        )
        .unwrap();
        let hosts = dir.path().join("hosts");
        fs::write(&hosts, hosts_fixture()).unwrap();
        let err = apply(&rendered, &sites_path, &hosts).unwrap_err();
        assert!(
            matches!(&err, Error::Internal(message) if message.contains("stale")),
            "{err:?}"
        );
        // And the hosts file was not touched.
        assert_eq!(fs::read_to_string(&hosts).unwrap(), hosts_fixture());
    }

    /// The elevated helper parses a store that carries a running directory
    /// and HTTPS off, with no disk read: the hosts block is the same.
    #[test]
    fn the_plan_accepts_a_store_with_a_running_directory_and_https_off() {
        let (dir, paths) = profile();
        let site = Site {
            web_dir: "public".to_owned(),
            https: false,
            ..one_site(&paths)
        };
        let store = serde_json::to_vec(std::slice::from_ref(&site)).unwrap();
        let block = render_block(std::slice::from_ref(&site));
        let named = dir.path().join("named-only");

        let planned = plan(
            block.as_bytes(),
            &named,
            &store,
            &named,
            hosts_fixture().as_bytes(),
            &named,
        )
        .unwrap();

        let HostsPlan::Write(merged) = planned else {
            panic!("the block was not merged");
        };
        assert!(merged.contains("127.0.0.1 myapp.test"), "{merged}");
    }

    /// Root opens only an absolute path to a regular file of at most
    /// 1 MiB, never through a symlink, and never blocks on a FIFO.
    #[cfg(unix)]
    #[test]
    fn root_reads_only_small_regular_files_by_absolute_path() {
        let dir = TempDir::new("helper-read");
        let file = dir.path().join("ca.crt");
        fs::write(&file, b"bytes").unwrap();
        assert_eq!(read_helper_input(&file).unwrap(), b"bytes");

        let refused = |path: &Path, why: &str| {
            let err = read_helper_input(path).unwrap_err();
            assert!(err.to_string().contains(why), "{}: {err}", path.display());
        };
        refused(Path::new("ca.crt"), "absolute");

        let link = dir.path().join("link.crt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        refused(&link, "symbolic link");

        let fifo = dir.path().join("fifo.crt");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        refused(&fifo, "regular file");
        refused(dir.path(), "regular file");

        let big = dir.path().join("big.crt");
        fs::write(&big, vec![b'a'; MAX_HELPER_INPUT as usize + 1]).unwrap();
        refused(&big, "larger than");
        fs::write(&big, vec![b'a'; MAX_HELPER_INPUT as usize]).unwrap();
        assert_eq!(
            read_helper_input(&big).unwrap().len(),
            MAX_HELPER_INPUT as usize
        );
    }

    /// The helper reads its two named inputs as `setup-apply` does: a
    /// relative path or an input over 1 MiB is refused before any parse.
    #[test]
    fn apply_refuses_a_relative_or_oversized_input() {
        let (dir, paths) = profile();
        let sites_path = site::store_path(&paths);
        site::save(&paths, &[one_site(&paths)]).unwrap();
        let rendered = dir.path().join("block");
        fs::write(&rendered, render_block(&[one_site(&paths)])).unwrap();
        let hosts = dir.path().join("hosts");
        fs::write(&hosts, hosts_fixture()).unwrap();

        let err = apply(Path::new("block"), &sites_path, &hosts).unwrap_err();
        assert!(err.to_string().contains("not an absolute path"), "{err}");

        let big = dir.path().join("big.json");
        fs::write(&big, vec![b' '; MAX_HELPER_INPUT as usize + 1]).unwrap();
        let err = apply(&rendered, &big, &hosts).unwrap_err();
        assert!(err.to_string().contains("larger than 1 MiB"), "{err}");
        assert_eq!(fs::read_to_string(&hosts).unwrap(), hosts_fixture());
    }

    #[test]
    fn apply_refuses_a_malformed_store() {
        let (dir, _paths) = profile();
        let sites_path = dir.path().join("not-json");
        fs::write(&sites_path, b"not json").unwrap();
        let rendered = dir.path().join("block");
        fs::write(&rendered, b"").unwrap();
        let hosts = dir.path().join("hosts");
        fs::write(&hosts, hosts_fixture()).unwrap();
        let err = apply(&rendered, &sites_path, &hosts).unwrap_err();
        assert!(matches!(err, Error::SiteStoreInvalid { .. }), "{err:?}");
    }

    #[test]
    fn an_elevated_failure_names_its_cause() {
        let what = "the site setup";
        let message =
            |tool, code, stderr: &[u8]| helper_failure(tool, code, what, stderr).to_string();
        for code in [126, 127] {
            let text = message(ElevateTool::Pkexec, Some(code), b"");
            assert!(text.contains("canceled or not authorized"), "{text}");
        }
        let text = message(ElevateTool::Pkexec, Some(2), b"ck setup-apply: usage\n");
        assert!(text.contains("did not accept its arguments"), "{text}");
        let text = message(
            ElevateTool::Pkexec,
            Some(1),
            b"ck setup-apply: /tmp/ca.crt is not a path-length-0 CA\n\x1b[31m",
        );
        assert!(
            text.starts_with("the helper refused the site setup"),
            "{text}"
        );
        assert!(text.contains("is not a path-length-0 CA"), "{text}");
        assert!(
            !text.contains('\u{1b}'),
            "control characters are escaped: {text}"
        );
        let long = vec![b'x'; 5000];
        assert!(message(ElevateTool::Pkexec, Some(1), &long).len() < 600);
        // Under sudo, exit 1 is also sudo's own failure.
        let text = message(ElevateTool::Sudo, Some(1), b"");
        assert_eq!(text, "sudo did not finish the site setup (exit 1)");
        // No message names a command to run instead.
        for code in [None, Some(1), Some(2), Some(126), Some(127), Some(3)] {
            assert!(!message(ElevateTool::Pkexec, code, b"").contains("`ck"));
        }
    }

    #[test]
    fn helper_commands_run_the_tool_then_the_program_and_its_args() {
        let exe = Path::new("/usr/bin/ck-desktop");
        let args = ["hosts-apply", "--rendered", "/tmp/a", "--sites", "/tmp/b"];
        for (tool, wanted) in [
            (
                ElevateTool::Pkexec,
                format!("{PKEXEC:?} \"/usr/bin/ck-desktop\""),
            ),
            (
                ElevateTool::Sudo,
                "\"sudo\" \"/usr/bin/ck-desktop\"".to_owned(),
            ),
        ] {
            let command = helper_command(exe, &args, tool);
            let rendered = format!("{command:?}");
            assert!(rendered.contains(&wanted), "{tool:?}: {rendered}");
            for arg in args {
                assert!(rendered.contains(&format!("\"{arg}\"")), "{rendered}");
            }
        }
    }

    /// pkexec is never looked up on `PATH` on Linux, and a missing file at its
    /// absolute path fails as "not found", the error `launch_as` falls back
    /// to sudo on.
    #[cfg(target_os = "linux")]
    #[test]
    fn pkexec_is_absolute_and_a_missing_one_reads_as_not_found() {
        assert_eq!(PKEXEC, "/usr/bin/pkexec");
        let dir = TempDir::new("pkexec");
        let missing = dir.path().join("pkexec");
        let error = {
            let _spawns = crate::test_support::spawn_guard();
            Command::new(&missing).output().unwrap_err()
        };
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
