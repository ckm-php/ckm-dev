//! What the sites need running (round 25): the first-run default of the
//! app's engine boot and the window's Start all.

use std::collections::HashSet;

use crate::config;
use crate::ports;
use crate::service::spec::ServiceId;
use crate::site::Site;

/// The services to start for `sites`: MySQL, the `php-<line>` service of
/// each site's line, and Nginx, kept only when `registered` has them (a
/// runtime that is not installed registers no service). The result follows
/// `registered`'s order, which is the registry's start order: the database
/// first, then the PHP lines, then the front door.
///
/// Pure: no disk, no supervisor. A site whose line has no fixed FPM port
/// (D15) cannot have a service and adds nothing.
pub fn needed(sites: &[Site], registered: &[ServiceId]) -> Vec<ServiceId> {
    let lines: HashSet<ServiceId> = sites
        .iter()
        .filter(|site| ports::php_fpm(&site.php_line).is_some())
        .map(|site| config::fpm_service_id(&site.php_line))
        .collect();
    registered
        .iter()
        .filter(|id| matches!(id.as_str(), "mysql" | "nginx") || lines.contains(*id))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn ids(texts: &[&str]) -> Vec<ServiceId> {
        texts
            .iter()
            .map(|text| ServiceId::new(*text).unwrap())
            .collect()
    }

    fn site(slug: &str, line: &str) -> Site {
        Site {
            slug: slug.to_owned(),
            root: PathBuf::from("/srv").join(slug),
            php_line: line.to_owned(),
            front_controller: false,
            web_dir: String::new(),
            https: true,
        }
    }

    #[test]
    fn needed_is_the_database_the_sites_lines_and_nginx_in_registry_order() {
        let registered = ids(&["mysql", "php-8-3", "php-8-4", "php-8-5", "nginx", "dummy"]);
        let sites = [site("a", "8.5"), site("b", "8.3"), site("c", "8.5")];
        assert_eq!(
            needed(&sites, &registered),
            ids(&["mysql", "php-8-3", "php-8-5", "nginx"])
        );

        // A site's line that is not installed has no registered service.
        let registered = ids(&["php-8-4", "nginx"]);
        assert_eq!(needed(&sites, &registered), ids(&["nginx"]));

        // No sites still serves phpMyAdmin: the database and the front door.
        let registered = ids(&["mysql", "php-8-5", "nginx"]);
        assert_eq!(needed(&[], &registered), ids(&["mysql", "nginx"]));
        assert!(needed(&sites, &[]).is_empty());
    }
}
