//! The Logs page's reader: the engine log, each service's log and each
//! site's Nginx logs, named by an id the window can only choose from the
//! list ([`sources`]); the window never sends a path.
//!
//! - **Ids:** `engine`, `service:<service id>`, `site:<slug>:access` and
//!   `site:<slug>:error`. Each maps to one fixed path under
//!   `<data>/logs/` ([`Paths::supervisor_log`], [`Paths::service_log`],
//!   [`Paths::site_access_log`], [`Paths::site_error_log`]). A service id
//!   and a slug hold only `a-z`, `0-9` and `-`, so no id can name a folder
//!   above, a separator or a rotated `.1` file.
//! - **Reads** open the file without following a link, require a regular
//!   file and return at most [`MAX_READ_BYTES`] per call, from a line
//!   boundary. Control and bidi characters are replaced (the supervisor
//!   log's rule) and each line gets a guessed [`LogLevel`].

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::branding;
use crate::error::{Error, Result, escape_untrusted};
use crate::paths::Paths;
use crate::service::spec::ServiceId;

/// The most one [`tail`] or [`read_from`] call returns.
pub const MAX_READ_BYTES: u64 = 256 * 1024;

/// How many leading words of a line may name its level. Every format the
/// services write puts the level within its first few words; the rest is
/// the message, which may hold any word, and an access log's request path
/// starts after them.
const LEVEL_WORDS: usize = 6;

const SERVICE_PREFIX: &str = "service:";
const SITE_PREFIX: &str = "site:";
const ACCESS_SUFFIX: &str = ".access.log";
const ERROR_SUFFIX: &str = ".error.log";

/// What a log belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    /// The supervisor's own log, "the CK Dev engine" in the window.
    Engine,
    Service,
    SiteAccess,
    SiteError,
}

/// One log the page can show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogSource {
    /// The id [`tail`] and [`read_from`] take.
    pub id: String,
    /// What the list shows: "CK Dev engine", "nginx", "myapp.test access".
    pub label: String,
    pub kind: LogKind,
    /// The service id or the site slug; `None` for the engine.
    pub owner: Option<String>,
    /// The file's size in bytes when listed.
    pub size: u64,
}

/// A level guessed from a line's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warning,
    Info,
    Debug,
}

/// One line, made safe to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub text: String,
    /// `None` when the line names no level.
    pub level: Option<LogLevel>,
}

/// What one read returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogChunk {
    pub id: String,
    pub lines: Vec<LogLine>,
    /// Where the next [`read_from`] starts: the end of the last whole line
    /// returned.
    pub offset: u64,
    /// The file was shorter than the offset asked for (it was rotated), so
    /// this read started again at its beginning.
    pub reset: bool,
    /// Older text was left out to stay within [`MAX_READ_BYTES`].
    pub truncated: bool,
}

/// The logs that exist now, the engine first, then the services and the
/// sites in name order. Only regular files are listed; the folders are
/// read directly, so a broken site store or a stopped engine still lists
/// what is on disk.
pub fn sources(paths: &Paths) -> Result<Vec<LogSource>> {
    let mut list = Vec::new();
    if let Some(size) = file_size(&paths.supervisor_log())? {
        list.push(source(LogId::Engine, size));
    }
    let mut services = Vec::new();
    for (name, size) in files_in(&paths.service_logs_dir())? {
        if let Some(id) = name
            .strip_suffix(".log")
            .and_then(|id| ServiceId::new(id).ok())
        {
            services.push((LogId::Service(id), size));
        }
    }
    services.sort_by(|(a, _), (b, _)| a.sort_key().cmp(&b.sort_key()));
    list.extend(services.into_iter().map(|(id, size)| source(id, size)));
    let mut sites = Vec::new();
    for (name, size) in files_in(&paths.site_logs_dir())? {
        let (slug, id) = if let Some(slug) = name.strip_suffix(ACCESS_SUFFIX) {
            (slug, LogId::SiteAccess(slug.to_owned()))
        } else if let Some(slug) = name.strip_suffix(ERROR_SUFFIX) {
            (slug, LogId::SiteError(slug.to_owned()))
        } else {
            continue;
        };
        if is_slug(slug) {
            sites.push((id, size));
        }
    }
    sites.sort_by(|(a, _), (b, _)| a.sort_key().cmp(&b.sort_key()));
    list.extend(sites.into_iter().map(|(id, size)| source(id, size)));
    Ok(list)
}

/// The last `max_bytes` (at most [`MAX_READ_BYTES`]) of the log `id`,
/// starting at a line boundary. A log whose file does not exist yet reads
/// as empty.
pub fn tail(paths: &Paths, id: &str, max_bytes: u64) -> Result<LogChunk> {
    let path = resolve(paths, id)?;
    let Some((mut file, len)) = open(&path)? else {
        return Ok(chunk(id, Vec::new(), 0, false, false));
    };
    let want = max_bytes.min(MAX_READ_BYTES);
    let start = len.saturating_sub(want);
    // One byte before `start` says whether `start` begins a line.
    let read_start = start.saturating_sub(1);
    let buf = read_window(&mut file, &path, read_start, want + (start - read_start))?;
    let body_start = if start > 0 {
        match buf.iter().position(|&byte| byte == b'\n') {
            Some(newline) => newline + 1,
            // The whole window is the end of one line that began earlier.
            None => {
                let end = read_start + buf.len() as u64;
                return Ok(chunk(id, Vec::new(), end, false, true));
            }
        }
    } else {
        0
    };
    let (lines, used) = whole_lines(&buf[body_start..], false);
    let offset = read_start + (body_start + used) as u64;
    Ok(chunk(id, lines, offset, false, start > 0))
}

/// The whole lines of the log `id` after `offset`, at most
/// [`MAX_READ_BYTES`]; Follow calls it with the last chunk's `offset`. An
/// offset past the end means the log was rotated: the read starts again at
/// its beginning and says so.
pub fn read_from(paths: &Paths, id: &str, offset: u64) -> Result<LogChunk> {
    let path = resolve(paths, id)?;
    let Some((mut file, len)) = open(&path)? else {
        return Ok(chunk(id, Vec::new(), 0, offset > 0, false));
    };
    let (start, reset) = if offset > len {
        (0, true)
    } else {
        (offset, false)
    };
    let buf = read_window(&mut file, &path, start, MAX_READ_BYTES)?;
    // A full window with no line break would never move on, so it is
    // returned as one line.
    let full = buf.len() as u64 == MAX_READ_BYTES;
    let (lines, used) = whole_lines(&buf, full);
    Ok(chunk(id, lines, start + used as u64, reset, false))
}

/// A log the reader knows. Every variant maps to one fixed file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LogId {
    Engine,
    Service(ServiceId),
    SiteAccess(String),
    SiteError(String),
}

impl LogId {
    /// Reads an id the window sent; `None` for anything outside the four
    /// shapes.
    fn parse(id: &str) -> Option<Self> {
        if id == "engine" {
            return Some(Self::Engine);
        }
        if let Some(service) = id.strip_prefix(SERVICE_PREFIX) {
            return ServiceId::new(service).ok().map(Self::Service);
        }
        let (slug, which) = id.strip_prefix(SITE_PREFIX)?.split_once(':')?;
        if !is_slug(slug) {
            return None;
        }
        match which {
            "access" => Some(Self::SiteAccess(slug.to_owned())),
            "error" => Some(Self::SiteError(slug.to_owned())),
            _ => None,
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Engine => "engine".to_owned(),
            Self::Service(id) => format!("{SERVICE_PREFIX}{id}"),
            Self::SiteAccess(slug) => format!("{SITE_PREFIX}{slug}:access"),
            Self::SiteError(slug) => format!("{SITE_PREFIX}{slug}:error"),
        }
    }

    fn path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::Engine => paths.supervisor_log(),
            Self::Service(id) => paths.service_log(id),
            Self::SiteAccess(slug) => paths.site_access_log(slug),
            Self::SiteError(slug) => paths.site_error_log(slug),
        }
    }

    /// Name order, with a site's access log before its error log.
    fn sort_key(&self) -> (&str, u8) {
        match self {
            Self::Engine => ("", 0),
            Self::Service(id) => (id.as_str(), 0),
            Self::SiteAccess(slug) => (slug.as_str(), 0),
            Self::SiteError(slug) => (slug.as_str(), 1),
        }
    }
}

fn source(id: LogId, size: u64) -> LogSource {
    let (label, kind, owner) = match &id {
        LogId::Engine => (
            format!("{} engine", branding::DISPLAY_NAME),
            LogKind::Engine,
            None,
        ),
        LogId::Service(service) => (
            service.as_str().to_owned(),
            LogKind::Service,
            Some(service.as_str().to_owned()),
        ),
        LogId::SiteAccess(slug) => (
            format!("{slug}.test access"),
            LogKind::SiteAccess,
            Some(slug.clone()),
        ),
        LogId::SiteError(slug) => (
            format!("{slug}.test errors"),
            LogKind::SiteError,
            Some(slug.clone()),
        ),
    };
    LogSource {
        id: id.id(),
        label,
        kind,
        owner,
        size,
    }
}

/// A site slug's shape (`site::validate_slug`): 1 to 63 of `a-z`, `0-9`
/// and `-`, not starting or ending with `-`.
fn is_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 63
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
}

fn resolve(paths: &Paths, id: &str) -> Result<PathBuf> {
    LogId::parse(id)
        .map(|log| log.path(paths))
        .ok_or_else(|| Error::Internal(format!("there is no log \"{}\"", escape_untrusted(id))))
}

fn chunk(id: &str, lines: Vec<LogLine>, offset: u64, reset: bool, truncated: bool) -> LogChunk {
    LogChunk {
        id: id.to_owned(),
        lines,
        offset,
        reset,
        truncated,
    }
}

/// The size of the regular file at `path`, not following a link; `None`
/// when there is no such file.
fn file_size(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(Some(meta.len())),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect", path, e)),
    }
}

/// The names and sizes of the regular files in `dir` (links are skipped);
/// nothing when the folder does not exist yet.
fn files_in(dir: &Path) -> Result<Vec<(String, u64)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("list", dir, e)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("list", dir, e))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // `DirEntry::metadata` does not follow a link.
        let meta = entry
            .metadata()
            .map_err(|e| Error::io("inspect", entry.path(), e))?;
        if meta.file_type().is_file() {
            files.push((name, meta.len()));
        }
    }
    Ok(files)
}

/// Opens the log at `path` for reading without following a link, and
/// proves through the open handle that it is a regular file. `None` when
/// there is no file yet.
fn open(path: &Path) -> Result<Option<(File, u64)>> {
    let refuse = |why: &str| Error::Internal(format!("{} is refused: {why}", path.display()));
    let file = match open_no_follow(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(refuse("it is a symbolic link"));
            }
            return Err(Error::io("open", path, e));
        }
    };
    let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
    if !meta.is_file() {
        return Err(refuse("it is not a regular file"));
    }
    Ok(Some((file, meta.len())))
}

/// `O_NOFOLLOW | O_NONBLOCK`: a link at the path fails, and a FIFO planted
/// there does not block the open (the caller then refuses it).
#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    ck_sys::unix::open_no_follow(path)
}

/// Windows has no `O_NOFOLLOW`, so a link or reparse point at the path is
/// refused before the open. The data folder's DACL admits only this user,
/// SYSTEM and Administrators, so nobody else can swap the file in between.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || ck_sys::windows::is_reparse_point(&meta) {
        return Err(io::Error::other("it is a link or a reparse point"));
    }
    File::open(path)
}

/// At most `limit` bytes of `file` from `start`.
fn read_window(file: &mut File, path: &Path, start: u64, limit: u64) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))
        .map_err(|e| Error::io("read", path, e))?;
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| Error::io("read", path, e))?;
    Ok(buf)
}

/// The whole lines in `buf` and how many bytes they used, up to and with
/// the last line break; a last line without one is left for the next read.
/// With `force`, a buffer that holds no line break at all becomes one line.
fn whole_lines(buf: &[u8], force: bool) -> (Vec<LogLine>, usize) {
    match buf.iter().rposition(|&byte| byte == b'\n') {
        Some(last) => (
            buf[..last].split(|&byte| byte == b'\n').map(line).collect(),
            last + 1,
        ),
        None if force && !buf.is_empty() => (vec![line(buf)], buf.len()),
        None => (Vec::new(), 0),
    }
}

/// One line as text: invalid UTF-8 replaced, a trailing `\r` dropped, and
/// every character that could break the line or reorder how it shows
/// replaced by a space.
fn line(bytes: &[u8]) -> LogLine {
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| if is_unsafe(c) { ' ' } else { c })
        .collect();
    let level = guess_level(&text);
    LogLine { text, level }
}

/// Control characters, line and paragraph separators and bidi controls:
/// the supervisor log's rule (`supervisor::log`).
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

/// The first level word among the line's leading words, brackets and a
/// trailing colon aside: the engine's `info`/`warn`/`error`, Nginx's
/// `[error]`, PHP-FPM's `WARNING:`, PHP's `PHP Fatal error:` and MySQL's
/// `[Warning]` or `[Note]`. An access log line names none.
fn guess_level(text: &str) -> Option<LogLevel> {
    text.split_whitespace().take(LEVEL_WORDS).find_map(|word| {
        let word = word.trim_matches(['[', ']', ':']);
        match word.to_ascii_lowercase().as_str() {
            "emerg" | "alert" | "crit" | "critical" | "fatal" | "error" => Some(LogLevel::Error),
            "warn" | "warning" => Some(LogLevel::Warning),
            "notice" | "info" | "note" | "system" | "deprecated" => Some(LogLevel::Info),
            "debug" => Some(LogLevel::Debug),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn profile(tag: &str) -> (TempDir, Paths) {
        let root = TempDir::new(tag);
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        (root, paths)
    }

    /// Only the four id shapes are read; anything that could name another
    /// file (a folder above, a separator, a rotated `.1` file, another
    /// suffix) is refused before any path is built.
    #[test]
    fn an_unknown_id_is_refused() {
        let (_root, paths) = profile("logs-ids");
        fs::write(
            paths.supervisor_log(),
            b"2026-12-09T09:14:02Z info started\n",
        )
        .unwrap();
        assert!(tail(&paths, "engine", MAX_READ_BYTES).is_ok());
        for id in [
            "",
            "Engine",
            "supervisor",
            "service:",
            "service:../supervisor",
            "service:nginx.log.1",
            "service:Nginx",
            "service:a/b",
            "site:",
            "site::access",
            "site:../x:access",
            "site:a/b:error",
            "site:a\\b:error",
            "site:-a:access",
            "site:myapp:other",
            "site:myapp:access:x",
            "site:myapp",
            "../logs/supervisor.log",
            "/etc/passwd",
        ] {
            assert!(tail(&paths, id, MAX_READ_BYTES).is_err(), "{id:?} was read");
            assert!(read_from(&paths, id, 0).is_err(), "{id:?} was read");
        }
        // A well-formed id whose log is not there yet reads as empty.
        let empty = tail(&paths, "site:myapp:access", MAX_READ_BYTES).unwrap();
        assert!(empty.lines.is_empty());
        assert_eq!(empty.offset, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_log_file_is_refused() {
        let (root, paths) = profile("logs-link");
        let elsewhere = root.path().join("secret.txt");
        fs::write(&elsewhere, b"not a log\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, paths.site_access_log("myapp")).unwrap();

        let error = tail(&paths, "site:myapp:access", MAX_READ_BYTES).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert!(read_from(&paths, "site:myapp:access", 0).is_err());
        // The list never offers it.
        assert!(sources(&paths).unwrap().is_empty());
    }

    /// A log over the cap gives at most the cap, from a line boundary, and
    /// Follow moves on from the end of the last whole line.
    #[test]
    fn a_large_log_returns_at_most_the_cap_from_a_line_boundary() {
        let (_root, paths) = profile("logs-large");
        let mut text = String::new();
        let mut n = 0;
        while text.len() as u64 <= 2 * MAX_READ_BYTES {
            text.push_str(&format!("line {n:06} {}\n", "x".repeat(50)));
            n += 1;
        }
        // A last line still being written.
        text.push_str("partial");
        let id = ServiceId::new("nginx").unwrap();
        fs::write(paths.service_log(&id), &text).unwrap();
        let size = text.len() as u64;

        let end = tail(&paths, "service:nginx", u64::MAX).unwrap();
        assert!(end.truncated);
        let bytes: usize = end.lines.iter().map(|line| line.text.len() + 1).sum();
        assert!(bytes as u64 <= MAX_READ_BYTES, "{bytes} bytes");
        assert!(end.lines.iter().all(|line| line.text.starts_with("line ")));
        assert_eq!(
            end.lines.last().unwrap().text,
            format!("line {:06} {}", n - 1, "x".repeat(50))
        );
        assert_eq!(end.offset, size - "partial".len() as u64);

        let small = tail(&paths, "service:nginx", 200).unwrap();
        assert!(small.lines.len() <= 3, "{:?}", small.lines);
        assert!(
            small
                .lines
                .iter()
                .all(|line| line.text.starts_with("line "))
        );

        let first = read_from(&paths, "service:nginx", 0).unwrap();
        assert!(!first.reset);
        assert!(first.offset <= MAX_READ_BYTES);
        assert_eq!(
            first.lines[0].text,
            format!("line 000000 {}", "x".repeat(50))
        );
        assert_eq!(text.as_bytes()[first.offset as usize - 1], b'\n');

        // An offset past the end: the log was rotated, so it starts over.
        let rotated = read_from(&paths, "service:nginx", size + 1).unwrap();
        assert!(rotated.reset);
        assert_eq!(rotated.lines[0].text, first.lines[0].text);

        // A full window with no line break still moves on.
        fs::write(
            paths.supervisor_log(),
            "y".repeat(MAX_READ_BYTES as usize + 10),
        )
        .unwrap();
        let unbroken = read_from(&paths, "engine", 0).unwrap();
        assert_eq!(unbroken.lines.len(), 1);
        assert_eq!(unbroken.offset, MAX_READ_BYTES);
    }

    #[test]
    fn control_and_bidi_characters_are_replaced() {
        let (_root, paths) = profile("logs-unsafe");
        let mut bytes = "a\u{1b}[31mb\tc\u{2028}d\u{200E}e\u{202E}f\u{2066}g\u{2069}h\r\n"
            .as_bytes()
            .to_vec();
        bytes.extend_from_slice(b"\xff\xfe\n");
        fs::write(paths.site_error_log("myapp"), bytes).unwrap();
        let chunk = tail(&paths, "site:myapp:error", MAX_READ_BYTES).unwrap();
        assert_eq!(chunk.lines[0].text, "a [31mb c d e f g h");
        // Invalid UTF-8 shows as replacement characters, never raw bytes.
        assert_eq!(chunk.lines[1].text, "\u{fffd}\u{fffd}");
    }

    #[test]
    fn levels_are_guessed_from_each_tools_format() {
        let cases = [
            (
                "2026-12-09T09:14:02Z info nginx: started, pid 2401",
                Some(LogLevel::Info),
            ),
            (
                "2026-12-09T09:14:03Z warn nginx: slow",
                Some(LogLevel::Warning),
            ),
            (
                "2026/12/09 09:15:11 [error] 2402#0: *3 PHP Warning",
                Some(LogLevel::Error),
            ),
            (
                "2026/12/09 09:14:03 [notice] 2401#0: start worker",
                Some(LogLevel::Info),
            ),
            (
                "[09-Dec-2026 09:40:17] WARNING: [pool www] max_children",
                Some(LogLevel::Warning),
            ),
            (
                "[09-Dec-2026 09:41:00 UTC] PHP Fatal error:  Uncaught",
                Some(LogLevel::Error),
            ),
            (
                "2026-12-09T09:14:02.1Z 0 [Warning] [MY-010068] [Server]",
                Some(LogLevel::Warning),
            ),
            (
                "2026-12-09T09:14:02.1Z 0 [System] [MY-010116] [Server]",
                Some(LogLevel::Info),
            ),
            (
                "127.0.0.1 - - [09/Dec/2026:09:15:10 +0000] \"GET /error HTTP/1.1\" 500 12",
                None,
            ),
            ("", None),
        ];
        for (text, level) in cases {
            assert_eq!(guess_level(text), level, "{text}");
        }
    }

    #[test]
    fn sources_list_what_exists_in_order() {
        let (_root, paths) = profile("logs-sources");
        assert!(sources(&paths).unwrap().is_empty());
        fs::write(paths.supervisor_log(), b"x\n").unwrap();
        for name in [
            "php-8-5.log",
            "mysql.log",
            "nginx.log",
            "nginx.log.1",
            "Bad.log",
        ] {
            fs::write(paths.service_logs_dir().join(name), b"x\n").unwrap();
        }
        for name in [
            "zulu.access.log",
            "alpha.error.log",
            "alpha.access.log",
            "alpha.access.log.1",
            "notes.txt",
        ] {
            fs::write(paths.site_logs_dir().join(name), b"x\n").unwrap();
        }
        let ids: Vec<String> = sources(&paths)
            .unwrap()
            .into_iter()
            .map(|source| source.id)
            .collect();
        assert_eq!(
            ids,
            [
                "engine",
                "service:mysql",
                "service:nginx",
                "service:php-8-5",
                "site:alpha:access",
                "site:alpha:error",
                "site:zulu:access",
            ]
        );
        // Every listed id reads.
        for id in &ids {
            assert_eq!(tail(&paths, id, MAX_READ_BYTES).unwrap().lines.len(), 1);
        }
    }
}
