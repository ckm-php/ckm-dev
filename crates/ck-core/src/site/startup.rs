//! A site's start-up command: one script of the user's own, such as a
//! database tunnel, that the engine runs as the user beside the site's
//! services, through `/bin/sh` on a private file it writes from the store
//! (`config::write_site_commands`). CK Dev never builds or interpolates
//! the script, never logs it, and never holds it to loopback (D20 binds
//! only CK Dev's own services).

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::service::spec::ServiceId;

/// The largest script a site keeps, in bytes.
pub const MAX_SCRIPT_BYTES: usize = 4096;

/// The lowest port a start-up command may declare: below it a port needs
/// privileges the engine never has.
pub const MIN_PORT: u16 = 1024;

/// Every start-up command's service id starts with this, and no other
/// service's does: the engine's own health (the launch's boot, Start all,
/// Apply) leaves these out, because each reports on its own site.
const ID_PREFIX: &str = "site-";

/// How much of the slug an id keeps: `site-` (5), these, `-` and 8 hex
/// characters stay within a service id's 32.
const SLUG_CHARS: usize = 18;

/// The script and the port it serves, when it serves one. Left out of
/// `sites.json` while unset.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Startup {
    /// Run by `/bin/sh` in the site directory, as written.
    pub script: String,
    /// The loopback port the command listens on: checked free before each
    /// start and awaited for readiness, never changed. Without one the
    /// command is ready once it stays alive two seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The script is the user's own text and may hold secrets, so a debug
/// print shows only its size.
impl fmt::Debug for Startup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Startup")
            .field("script", &format_args!("<{} bytes>", self.script.len()))
            .field("port", &self.port)
            .finish()
    }
}

impl Startup {
    /// Why the script or the port breaks a shape rule, if one does: a
    /// script of at most [`MAX_SCRIPT_BYTES`], not blank, with no control
    /// character but tab and newline; a port from [`MIN_PORT`] up. The
    /// message never quotes the script.
    pub(crate) fn problem(&self) -> Option<String> {
        if self.script.trim().is_empty() {
            return Some("the start-up script is empty".to_owned());
        }
        if self.script.len() > MAX_SCRIPT_BYTES {
            return Some(format!(
                "the start-up script is {} bytes; at most {MAX_SCRIPT_BYTES} are kept",
                self.script.len()
            ));
        }
        if self
            .script
            .chars()
            .any(|c| c.is_control() && c != '\t' && c != '\n')
        {
            return Some(
                "the start-up script holds a control character other than tab and newline \
                 (Windows line endings included)"
                    .to_owned(),
            );
        }
        match self.port {
            Some(port) if port < MIN_PORT => Some(format!(
                "the start-up port {port} is below {MIN_PORT}; choose one from {MIN_PORT} to 65535"
            )),
            _ => None,
        }
    }
}

/// The service id of `slug`'s start-up command:
/// `site-<the slug's first 18 characters>-<8 hex of the slug's SHA-256>`,
/// so it fits a service id and two long slugs that share their start
/// rarely meet. They can: a caller refuses a second site whose id is
/// taken.
pub fn service_id(slug: &str) -> Result<ServiceId> {
    let kept: String = slug.chars().take(SLUG_CHARS).collect();
    let digest = Sha256::digest(slug.as_bytes());
    let hash: String = digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ServiceId::new(format!("{ID_PREFIX}{kept}-{hash}"))
}

/// Whether `id` is a site's start-up command.
pub fn is_service(id: &ServiceId) -> bool {
    id.as_str().starts_with(ID_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup(script: &str, port: Option<u16>) -> Startup {
        Startup {
            script: script.to_owned(),
            port,
        }
    }

    #[test]
    fn the_script_and_port_rules() {
        for good in [
            startup("ssh -N -L 15433:db:5432 tunnel", None),
            startup("cd api\n\texec ./run\n", Some(MIN_PORT)),
            startup(&"x".repeat(MAX_SCRIPT_BYTES), Some(65535)),
        ] {
            assert_eq!(good.problem(), None, "{good:?}");
        }
        for (bad, expected) in [
            (startup(" \n\t", None), "is empty"),
            (
                startup(&"x".repeat(MAX_SCRIPT_BYTES + 1), None),
                "4097 bytes",
            ),
            (startup("echo a\r\necho b", None), "control character"),
            (startup("echo \u{1b}[31m", None), "control character"),
            (startup("run", Some(0)), "below 1024"),
            (startup("run", Some(80)), "below 1024"),
        ] {
            let problem = bad.problem().unwrap_or_default();
            assert!(problem.contains(expected), "{bad:?}: {problem}");
        }
        // Neither a refusal nor a debug print shows the script.
        let secret = startup("export TOKEN=hunter2\r\n", None);
        assert!(!secret.problem().unwrap().contains("hunter2"));
        assert!(!format!("{secret:?}").contains("hunter2"));
    }

    #[test]
    fn the_id_keeps_18_slug_characters_and_a_hash() {
        let short = service_id("myapp").unwrap();
        assert!(short.as_str().starts_with("site-myapp-"), "{short}");
        assert_eq!(short.as_str().len(), "site-myapp-".len() + 8);
        assert!(is_service(&short));

        // The longest slug (63, the DNS label limit) still fits an id.
        let long = "a".repeat(63);
        let id = service_id(&long).unwrap();
        assert_eq!(id.as_str().len(), 32);
        assert!(
            id.as_str()
                .starts_with(&format!("site-{}-", "a".repeat(18)))
        );
        // Slugs that share 18 characters differ by their hash.
        assert_ne!(
            service_id("a-very-long-site-name-1").unwrap(),
            service_id("a-very-long-site-name-2").unwrap()
        );
        // Stable: ids are kept in records and the desired list.
        assert_eq!(service_id("myapp").unwrap(), short);

        for other in ["nginx", "php-8-5", "mysql", "sites"] {
            assert!(!is_service(&ServiceId::new(other).unwrap()), "{other}");
        }
    }
}
