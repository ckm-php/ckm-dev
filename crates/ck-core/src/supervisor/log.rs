//! The supervisor's log: one UTC line per event on stderr, which `client::ensure` redirects to
//! `logs/supervisor.log`.

use std::fmt::Display;
use std::io::{self, Write};

use time::OffsetDateTime;

/// Messages may carry client names, so one cannot fill the log.
const MAX_MESSAGE_CHARS: usize = 2000;

pub(super) fn info(message: impl Display) {
    write("info", &message);
}

pub(super) fn warn(message: impl Display) {
    write("warn", &message);
}

pub(super) fn error(message: impl Display) {
    write("error", &message);
}

/// Best effort; `eprintln!` would panic on failure.
fn write(level: &str, message: &dyn Display) {
    let line = line(OffsetDateTime::now_utc(), level, &message.to_string());
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

/// Unsafe characters become spaces, so each entry stays on one line.
fn line(at: OffsetDateTime, level: &str, message: &str) -> String {
    let mut line = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z {level} ",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
    );
    line.extend(
        message
            .chars()
            .take(MAX_MESSAGE_CHARS)
            .map(|c| if is_unsafe(c) { ' ' } else { c }),
    );
    line.push('\n');
    line
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_and_bidi_controls_become_spaces() {
        let message = "a\nb\u{2028}c\u{2029}d\u{200E}e\u{202E}f\u{2066}g\u{2069}h";
        assert_eq!(
            line(OffsetDateTime::UNIX_EPOCH, "info", message),
            "1970-01-01T00:00:00Z info a b c d e f g h\n"
        );
    }
}
