//! The one table of runtimes; every per-runtime rule reads it. `release.sh`, `ck-release` and `ck`
//! keep their own lists, compared by tests.

use crate::ports;

/// How a runtime's versions are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One version in each PHP line.
    Php,
    /// One version in one slot.
    Slot,
    /// No slot or service; the newest installed version is used.
    Tool,
}

/// One runtime.
#[derive(Debug, PartialEq, Eq)]
pub struct RuntimeKind {
    pub name: &'static str,
    pub kind: Kind,
    /// The service running a slot; `None` for PHP and tools.
    pub service: Option<&'static str>,
    /// PHP starts for the sites that need it instead.
    pub fleet: bool,
    /// Lines are the major alone.
    pub major_lines: bool,
    pub any_line_update: bool,
    /// PHP's ports are per line (`ports::php_fpm`).
    pub ports: &'static [(&'static str, u16)],
}

impl RuntimeKind {
    /// Whether it runs a service of its own, named after it (a PHP line's is `php-<line>`).
    pub fn has_own_service(&self) -> bool {
        self.kind == Kind::Php || self.service == Some(self.name)
    }

    /// Lines install side by side.
    pub fn has_parallel_lines(&self) -> bool {
        self.kind == Kind::Php || (self.kind == Kind::Tool && self.major_lines)
    }
}

/// Slots in launch order.
pub const ALL: [RuntimeKind; 10] = [
    RuntimeKind {
        name: "php",
        kind: Kind::Php,
        service: None,
        fleet: false,
        major_lines: false,
        any_line_update: false,
        ports: &[],
    },
    RuntimeKind {
        name: "nginx",
        kind: Kind::Slot,
        service: Some("nginx"),
        fleet: true,
        major_lines: false,
        any_line_update: true,
        ports: &[("HTTP", ports::WEB), ("HTTPS", ports::HTTPS)],
    },
    RuntimeKind {
        name: "mysql",
        kind: Kind::Slot,
        service: Some("mysql"),
        fleet: true,
        major_lines: false,
        any_line_update: false,
        ports: &[("MySQL", ports::MYSQL)],
    },
    RuntimeKind {
        name: "postgresql",
        kind: Kind::Slot,
        service: Some("postgresql"),
        fleet: true,
        major_lines: true,
        any_line_update: false,
        ports: &[("PostgreSQL", ports::POSTGRESQL)],
    },
    RuntimeKind {
        name: "valkey",
        kind: Kind::Slot,
        service: Some("valkey"),
        fleet: true,
        major_lines: false,
        any_line_update: false,
        ports: &[("Valkey", ports::VALKEY)],
    },
    RuntimeKind {
        name: "mailpit",
        kind: Kind::Slot,
        service: Some("mailpit"),
        fleet: true,
        major_lines: false,
        any_line_update: true,
        ports: &[
            ("Mailpit SMTP", ports::MAIL_SMTP),
            ("Mailpit inbox", ports::MAIL_UI),
        ],
    },
    RuntimeKind {
        name: "phpmyadmin",
        kind: Kind::Slot,
        service: Some("nginx"),
        fleet: false,
        major_lines: false,
        any_line_update: true,
        ports: &[],
    },
    RuntimeKind {
        name: "adminer",
        kind: Kind::Slot,
        service: Some("nginx"),
        fleet: false,
        major_lines: false,
        any_line_update: true,
        ports: &[],
    },
    RuntimeKind {
        name: "composer",
        kind: Kind::Tool,
        service: None,
        fleet: false,
        major_lines: false,
        any_line_update: true,
        ports: &[],
    },
    RuntimeKind {
        name: "node",
        kind: Kind::Tool,
        service: None,
        fleet: false,
        major_lines: true,
        any_line_update: false,
        ports: &[],
    },
];

/// The row of the runtime `name`.
pub fn find(name: &str) -> Option<&'static RuntimeKind> {
    ALL.iter().find(|runtime| runtime.name == name)
}

/// The runtimes of `kind`, in table order.
pub fn of_kind(kind: Kind) -> impl Iterator<Item = &'static RuntimeKind> {
    ALL.iter().filter(move |runtime| runtime.kind == kind)
}
