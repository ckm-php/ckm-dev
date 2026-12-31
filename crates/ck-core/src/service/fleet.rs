//! What the sites need running (round 25): the first-run default of the
//! app's engine boot and the window's Start all.

use std::collections::HashSet;

use crate::Result;
use crate::config;
use crate::install;
use crate::paths::Paths;
use crate::ports;
use crate::service::spec::ServiceId;
use crate::site::{Site, startup};

/// The services to start for `sites`: MySQL, PostgreSQL, Valkey, Mailpit, the
/// `php-<line>` service of each site's line, and Nginx, kept only when
/// `registered` has them (a runtime that is not installed registers no
/// service). While phpMyAdmin is installed, the newest registered PHP
/// line starts too, because Nginx serves phpMyAdmin on it; while Adminer
/// is, the same line starts when it is 8.0 or newer, the only line Adminer
/// runs on (`adminer::php_line`). Each site's start-up command starts too.
/// The result follows `registered`'s order, which is the registry's start
/// order: the database and the other backing services first, then the PHP
/// lines, then the front door, then the start-up commands.
///
/// Pure: no disk, no supervisor. A site whose line has no fixed FPM port
/// (D15) cannot have a service and adds nothing.
pub fn needed(sites: &[Site], registered: &[ServiceId], tools: InstalledTools) -> Vec<ServiceId> {
    let mut wanted: HashSet<ServiceId> = sites
        .iter()
        .filter(|site| ports::php_fpm(&site.php_line).is_some())
        .map(|site| config::fpm_service_id(&site.php_line))
        .chain(
            sites
                .iter()
                .filter(|site| site.startup.is_some())
                .filter_map(|site| startup::service_id(&site.slug).ok()),
        )
        .collect();
    if let Some((line, newest)) = newest_line(registered)
        && (tools.phpmyadmin || (tools.adminer && line >= crate::adminer::MIN_PHP))
    {
        wanted.insert(newest.clone());
    }
    registered
        .iter()
        .filter(|id| {
            matches!(
                id.as_str(),
                "mysql" | "postgresql" | "valkey" | "mailpit" | "nginx"
            ) || wanted.contains(*id)
        })
        .cloned()
        .collect()
}

/// Which web tools are installed, for [`needed`]: each runs on a PHP line
/// that has to be started with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstalledTools {
    pub phpmyadmin: bool,
    pub adminer: bool,
}

/// The web tools installed in `paths`.
pub fn installed_tools(paths: &Paths) -> Result<InstalledTools> {
    let installed = install::installed(paths)?;
    let has = |name: &str| {
        installed
            .iter()
            .any(|runtime| runtime.name.as_str() == name)
    };
    Ok(InstalledTools {
        phpmyadmin: has("phpmyadmin"),
        adminer: has("adminer"),
    })
}

/// The newest registered `php-<major>-<minor>` line and its service,
/// compared as numbers: the line Nginx passes phpMyAdmin and Adminer to
/// (`config::render_nginx` takes the newest installed line, and the
/// registry registers one service per installed line).
fn newest_line(registered: &[ServiceId]) -> Option<((u32, u32), &ServiceId)> {
    registered
        .iter()
        .filter_map(|id| {
            let (major, minor) = id.as_str().strip_prefix("php-")?.split_once('-')?;
            Some(((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?), id))
        })
        .max_by_key(|(line, _)| *line)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const NONE: InstalledTools = InstalledTools {
        phpmyadmin: false,
        adminer: false,
    };
    const PHPMYADMIN: InstalledTools = InstalledTools {
        phpmyadmin: true,
        adminer: false,
    };
    const ADMINER: InstalledTools = InstalledTools {
        phpmyadmin: false,
        adminer: true,
    };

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
            startup: None,
        }
    }

    #[test]
    fn needed_is_the_database_the_sites_lines_and_nginx_in_registry_order() {
        let registered = ids(&["mysql", "php-8-3", "php-8-4", "php-8-5", "nginx", "dummy"]);
        let sites = [site("a", "8.5"), site("b", "8.3"), site("c", "8.5")];
        assert_eq!(
            needed(&sites, &registered, NONE),
            ids(&["mysql", "php-8-3", "php-8-5", "nginx"])
        );

        // A site's line that is not installed has no registered service.
        let registered = ids(&["php-8-4", "nginx"]);
        assert_eq!(needed(&sites, &registered, NONE), ids(&["nginx"]));

        // No sites: the database and the front door.
        let registered = ids(&["mysql", "php-8-5", "nginx"]);
        assert_eq!(needed(&[], &registered, NONE), ids(&["mysql", "nginx"]));
        assert!(needed(&sites, &[], PHPMYADMIN).is_empty());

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
            needed(&sites, &registered, NONE),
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
            needed(&[], &registered, NONE),
            ids(&["mysql", "postgresql", "valkey", "mailpit", "nginx"])
        );
    }

    /// A site's start-up command starts with the sites, once registered.
    #[test]
    fn a_sites_startup_command_is_needed_once_registered() {
        let mut with = site("api", "8.5");
        with.startup = Some(crate::site::Startup {
            script: "exec ./tunnel".to_owned(),
            port: None,
        });
        let command = startup::service_id("api").unwrap();
        let mut registered = ids(&["php-8-5", "nginx"]);
        registered.push(command.clone());
        let mut expected = ids(&["php-8-5", "nginx"]);
        expected.push(command);
        assert_eq!(
            needed(&[with.clone(), site("b", "8.5")], &registered, NONE),
            expected
        );
        assert_eq!(
            needed(&[with], &ids(&["php-8-5", "nginx"]), NONE),
            ids(&["php-8-5", "nginx"])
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
            needed(&sites, &registered, PHPMYADMIN),
            ids(&["mysql", "php-8-3", "php-8-10", "nginx"])
        );
        assert_eq!(
            needed(&sites, &registered, NONE),
            ids(&["mysql", "php-8-3", "nginx"])
        );
        assert_eq!(
            needed(&[], &registered, PHPMYADMIN),
            ids(&["mysql", "php-8-10", "nginx"])
        );
        let registered = ids(&["mysql", "nginx"]);
        assert_eq!(
            needed(&[], &registered, PHPMYADMIN),
            ids(&["mysql", "nginx"])
        );
    }

    /// An installed Adminer adds the same newest line, but only when it is
    /// 8.0 or newer: a computer with PHP 7.4 alone starts no line for it.
    #[test]
    fn adminer_adds_the_newest_line_only_from_8_0() {
        let registered = ids(&["postgresql", "valkey", "php-7-4", "php-8-10", "nginx"]);
        assert_eq!(
            needed(&[], &registered, ADMINER),
            ids(&["postgresql", "valkey", "php-8-10", "nginx"])
        );
        let registered = ids(&["postgresql", "php-7-4", "nginx"]);
        assert_eq!(
            needed(&[], &registered, ADMINER),
            ids(&["postgresql", "nginx"])
        );
    }
}
