//! The log reader behind the window's log views: the engine log, each
//! service's log and each site's Nginx logs, named by an id; the window
//! never sends a path.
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

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{Error, Result, escape_untrusted};
use crate::layout;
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

/// The last `max_bytes` (at most [`MAX_READ_BYTES`]) of the log `id`,
/// starting at a line boundary. A log whose file does not exist yet reads
/// as empty.
pub fn tail(paths: &Paths, id: &str, max_bytes: u64) -> Result<LogChunk> {
    let path = resolve(paths, id)?;
    let Some((mut file, len)) = layout::open_regular_no_follow(&path)? else {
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
    let Some((mut file, len)) = layout::open_regular_no_follow(&path)? else {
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

    fn path(&self, paths: &Paths) -> PathBuf {
        match self {
            Self::Engine => paths.supervisor_log(),
            Self::Service(id) => paths.service_log(id),
            Self::SiteAccess(slug) => paths.site_access_log(slug),
            Self::SiteError(slug) => paths.site_error_log(slug),
        }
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
    use std::fs;

    use super::*;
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
        // A site's start-up command's log, by its service id.
        let command = crate::site::startup::service_id("myapp").unwrap();
        assert!(tail(&paths, &format!("service:{command}"), MAX_READ_BYTES).is_ok());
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
}
