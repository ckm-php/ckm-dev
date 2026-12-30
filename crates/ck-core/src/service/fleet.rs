//! What the sites need running (round 25): the first-run default of the
//! app's engine boot and the window's Start all.

use std::collections::HashSet;

use crate::Result;
use crate::config;
use crate::install;
use crate::paths::Paths;
use crate::ports;
use crate::service::spec::ServiceId;
use crate::site::Site;

/// The services to start for `sites`: MySQL, PostgreSQL, Valkey, Mailpit, the
/// `php-<line>` service of each site's line, and Nginx, kept only when
/// `registered` has them (a runtime that is not installed registers no
/// service). While `phpmyadmin` is installed, the newest registered PHP
/// line starts too, because Nginx serves phpMyAdmin on it. The result
/// follows `registered`'s order, which is the registry's start order: the
/// database and the other backing services first, then the PHP lines, then
/// the front door.
///
/// Pure: no disk, no supervisor. A site whose line has no fixed FPM port
/// (D15) cannot have a service and adds nothing.
pub fn needed(sites: &[Site], registered: &[ServiceId], phpmyadmin: bool) -> Vec<ServiceId> {
    let mut lines: HashSet<ServiceId> = sites
        .iter()
        .filter(|site| ports::php_fpm(&site.php_line).is_some())
        .map(|site| config::fpm_service_id(&site.php_line))
        .collect();
    if phpmyadmin && let Some(newest) = newest_line(registered) {
        lines.insert(newest.clone());
    }
    registered
        .iter()
        .filter(|id| {
            matches!(
                id.as_str(),
                "mysql" | "postgresql" | "valkey" | "mailpit" | "nginx"
            ) || lines.contains(*id)
        })
        .cloned()
        .collect()
}

/// Whether a phpMyAdmin is installed, for [`needed`].
pub fn phpmyadmin_installed(paths: &Paths) -> Result<bool> {
    Ok(install::installed(paths)?
        .iter()
        .any(|runtime| runtime.name.as_str() == "phpmyadmin"))
}

/// The registered `php-<major>-<minor>` service of the newest line,
/// compared as numbers: the line Nginx's localhost server passes
/// phpMyAdmin to (`config::render_nginx` takes the newest installed line,
/// and the registry registers one service per installed line).
fn newest_line(registered: &[ServiceId]) -> Option<&ServiceId> {
    registered
        .iter()
        .filter_map(|id| {
            let (major, minor) = id.as_str().strip_prefix("php-")?.split_once('-')?;
            Some(((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?), id))
        })
        .max_by_key(|(line, _)| *line)
        .map(|(_, id)| id)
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
            rewrite: crate::site::Rewrite::CleanUrls,
            web_dir: String::new(),
            https: true,
            node: None,
        }
    }

    #[test]
    fn needed_is_the_database_the_sites_lines_and_nginx_in_registry_order() {
        let registered = ids(&["mysql", "php-8-3", "php-8-4", "php-8-5", "nginx", "dummy"]);
        let sites = [site("a", "8.5"), site("b", "8.3"), site("c", "8.5")];
        assert_eq!(
            needed(&sites, &registered, false),
            ids(&["mysql", "php-8-3", "php-8-5", "nginx"])
        );

        // A site's line that is not installed has no registered service.
        let registered = ids(&["php-8-4", "nginx"]);
        assert_eq!(needed(&sites, &registered, false), ids(&["nginx"]));

        // No sites: the database and the front door.
        let registered = ids(&["mysql", "php-8-5", "nginx"]);
        assert_eq!(needed(&[], &registered, false), ids(&["mysql", "nginx"]));
        assert!(needed(&sites, &[], true).is_empty());

        // Once installed, PostgreSQL, Valkey and Mailpit start with the
        // database, whether or not a site uses them.
        let registered = ids(&[
            "mysql",
            "postgresql",
            "valkey",
            "mailpit",
            "php-8-4",
            "php-8-5",
            "nginx",
            "dummy",
        ]);
        assert_eq!(
            needed(&sites, &registered, false),
            ids(&[
                "mysql",
                "postgresql",
                "valkey",
                "mailpit",
                "php-8-5",
                "nginx"
            ])
        );
        assert_eq!(
            needed(&[], &registered, false),
            ids(&["mysql", "postgresql", "valkey", "mailpit", "nginx"])
        );
    }

    /// An installed phpMyAdmin adds the newest registered line, compared as
    /// numbers (8.10 is newer than 8.9), whether or not a site uses it; it
    /// adds nothing while no PHP line is registered.
    #[test]
    fn phpmyadmin_adds_the_newest_line_only_while_installed() {
        let registered = ids(&["mysql", "php-8-3", "php-8-9", "php-8-10", "nginx"]);
        let sites = [site("a", "8.3")];
        assert_eq!(
            needed(&sites, &registered, true),
            ids(&["mysql", "php-8-3", "php-8-10", "nginx"])
        );
        assert_eq!(
            needed(&sites, &registered, false),
            ids(&["mysql", "php-8-3", "nginx"])
        );
        assert_eq!(
            needed(&[], &registered, true),
            ids(&["mysql", "php-8-10", "nginx"])
        );
        let registered = ids(&["mysql", "nginx"]);
        assert_eq!(needed(&[], &registered, true), ids(&["mysql", "nginx"]));
    }
}
