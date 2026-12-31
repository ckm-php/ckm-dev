//! Fixed service ports (D15) and the one fixed PHP-FPM port per PHP minor
//! line.
//!
//! D15 names the ports a user types: web `8900`, HTTPS `8443` and MySQL
//! `13306`. PostgreSQL, Valkey and Mailpit follow the same offset style, so
//! none clashes with a server the system already runs on a standard port.
//! Each PHP minor line gets one fixed loopback port of its own for PHP-FPM,
//! so a line's FastCGI address never changes between runs. No port
//! is ever silently reassigned (D15, D20): a line missing from the map has
//! no port, and the caller refuses such a line instead of picking one.

/// Nginx serves phpMyAdmin here, and later the sites (D15).
pub const WEB: u16 = 8900;

/// The HTTPS port (D15). Nothing listens here until TLS arrives (M5).
pub const HTTPS: u16 = 8443;

/// MySQL's classic protocol port (D15).
pub const MYSQL: u16 = 13306;

/// PostgreSQL (its own default is 5432).
pub const POSTGRESQL: u16 = 15432;

/// Valkey, the Redis-compatible server (Redis's own port is 6379).
pub const VALKEY: u16 = 16379;

/// Mailpit's SMTP port, where the sites' mail arrives.
pub const MAIL_SMTP: u16 = 11025;

/// Mailpit's web inbox and API.
pub const MAIL_UI: u16 = 18025;

/// One PHP minor line and its fixed PHP-FPM loopback port.
const PHP_FPM_PORTS: &[(&str, u16)] = &[
    ("8.5", 19_085),
    ("8.4", 19_084),
    ("8.3", 19_083),
    ("8.2", 19_082),
    ("8.1", 19_081),
    ("8.0", 19_080),
    ("7.4", 19_074),
];

/// Every fixed port CK Dev's own services listen on: the D15 ports, then
/// each PHP line's FPM port. A port a user chooses for their own program
/// (a site's start-up command) must be none of these.
pub fn fixed() -> impl Iterator<Item = u16> {
    [WEB, HTTPS, MYSQL, POSTGRESQL, VALKEY, MAIL_SMTP, MAIL_UI]
        .into_iter()
        .chain(PHP_FPM_PORTS.iter().map(|(_, port)| *port))
}

/// The fixed PHP-FPM loopback port of one PHP minor line, such as `"8.5"`.
///
/// `None` for a line the map does not hold: a version (`"8.5.13"`) is not a
/// line either. The caller refuses such a line instead of choosing a port.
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
        // A line is a line: versions, names and unknown lines have no port.
        for other in ["8.6", "9.0", "7.3", "8.5.13", "php", ""] {
            assert_eq!(php_fpm(other), None, "{other}");
        }
    }
}
