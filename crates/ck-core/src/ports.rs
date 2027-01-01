//! Fixed service ports (D15), and one PHP-FPM port per minor line. Never reassigned (D20).

use crate::runtime_kinds;

/// Web (D15).
pub const WEB: u16 = 8900;

/// HTTPS (D15).
pub const HTTPS: u16 = 8443;

/// MySQL (D15).
pub const MYSQL: u16 = 13306;

/// PostgreSQL (its own default is 5432).
pub const POSTGRESQL: u16 = 15432;

/// Valkey, the Redis-compatible server (Redis's own port is 6379).
pub const VALKEY: u16 = 16379;

/// Mailpit's SMTP port, where the sites' mail arrives.
pub const MAIL_SMTP: u16 = 11025;

/// Mailpit's web inbox and API.
pub const MAIL_UI: u16 = 18025;

const PHP_FPM_PORTS: &[(&str, u16)] = &[
    ("8.5", 19_085),
    ("8.4", 19_084),
    ("8.3", 19_083),
    ("8.2", 19_082),
    ("8.1", 19_081),
    ("8.0", 19_080),
    ("7.4", 19_074),
];

/// Every fixed port; a user's own program must use none of these.
pub fn fixed() -> impl Iterator<Item = u16> {
    runtime_kinds::ALL
        .iter()
        .flat_map(|runtime| runtime.ports.iter().map(|(_, port)| *port))
        .chain(PHP_FPM_PORTS.iter().map(|(_, port)| *port))
}

/// `None` for an unknown line; the caller refuses it.
pub fn php_fpm(line: &str) -> Option<u16> {
    PHP_FPM_PORTS
        .iter()
        .find(|(known, _)| *known == line)
        .map(|(_, port)| *port)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_fixed_ports_are_distinct_and_non_zero() {
        let ports: Vec<u16> = fixed().collect();
        assert!(ports.iter().all(|port| *port != 0), "{ports:?}");
        let unique: HashSet<_> = ports.iter().collect();
        assert_eq!(
            unique.len(),
            ports.len(),
            "every fixed port is its own: {ports:?}"
        );
    }

    #[test]
    fn each_php_line_has_one_fixed_fpm_port() {
        for (line, port) in PHP_FPM_PORTS {
            assert_eq!(php_fpm(line), Some(*port), "{line}");
        }
        for other in ["8.6", "9.0", "7.3", "8.5.13", "php", ""] {
            assert_eq!(php_fpm(other), None, "{other}");
        }
    }
}
