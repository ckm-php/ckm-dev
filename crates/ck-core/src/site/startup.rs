//! A site's start-up command: the user's own script run by `/bin/sh` beside the site's services,
//! from a private file. CK Dev never builds, logs or restricts it to loopback (D20 covers only CK
//! Dev's services).

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::service::spec::ServiceId;

/// The largest script a site keeps, in bytes.
pub const MAX_SCRIPT_BYTES: usize = 4096;

/// Lower ports need privileges the engine never has.
pub const MIN_PORT: u16 = 1024;

/// Engine health checks leave these out.
const ID_PREFIX: &str = "site-";

/// So `site-`, the slug part and 8 hex fit 32 characters.
const SLUG_CHARS: usize = 18;

/// The script and the port it serves, when it serves one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Startup {
    pub script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The script may hold secrets, so debug prints only its size.
impl fmt::Debug for Startup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Startup")
            .field("script", &format_args!("<{} bytes>", self.script.len()))
            .field("port", &self.port)
            .finish()
    }
}

impl Startup {
    /// The shape rule broken, if any; the message never quotes the script.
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

/// `site-<first 18 of slug>-<8 hex of SHA-256>`. Collisions are unlikely; the caller refuses a
/// taken id.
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
        // Neither errors nor debug output show the script.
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

        // 63 is the DNS label limit.
        let long = "a".repeat(63);
        let id = service_id(&long).unwrap();
        assert_eq!(id.as_str().len(), 32);
        assert!(
            id.as_str()
                .starts_with(&format!("site-{}-", "a".repeat(18)))
        );
        assert_ne!(
            service_id("a-very-long-site-name-1").unwrap(),
            service_id("a-very-long-site-name-2").unwrap()
        );
        // Ids are kept in records and the desired list, so stable.
        assert_eq!(service_id("myapp").unwrap(), short);

        for other in ["nginx", "php-8-5", "mysql", "sites"] {
            assert!(!is_service(&ServiceId::new(other).unwrap()), "{other}");
        }
    }
}
