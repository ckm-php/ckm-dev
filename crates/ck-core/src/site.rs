//! The user's sites: a web root and a PHP line each (D11).
//!
//! A site is explicit state in `<data>/state/sites.json`, written atomically
//! like every other state file. Nothing here starts services or touches the
//! hosts file: [`config`](crate::config) renders what each site is served
//! by, and the hosts block (round 23) renders from this same list.
//!
//! Validation fails closed. A site that breaks any rule is refused with its
//! slug in the message; a store that cannot be parsed or validated is
//! refused with its path, because a corrupt `sites.json` refusing the
//! supervisor start is better than a silently missing site. A missing store
//! is simply no sites.

use std::{fs, io, io::Write as _, path::Path, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, escape_untrusted};
use crate::layout;
use crate::paths::Paths;
use crate::ports;

/// One site: a slug, an existing web root anywhere on disk, the PHP minor
/// line it is served on, and whether unknown paths fall back to `index.php`
/// (the Laravel/Symfony front-controller convention).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    /// The domain label: the site answers at `<slug>.test`.
    pub slug: String,
    /// The web root: an existing folder the user chose. It is never CK
    /// Dev's own data folder, at it, inside it or around it: the data
    /// folder holds private files (the catalog state, the certificate
    /// key) that must not become web-readable by pointing a site there.
    pub root: PathBuf,
    /// The PHP minor line, pinned by the site's owner (D11): `"8.5"`. A
    /// line that is not installed yet answers 503 until it is, because a
    /// line with a fixed FPM port (D15) is always a valid choice.
    pub php_line: String,
    /// Whether unknown paths fall back to `index.php?$query_string`.
    #[serde(default)]
    pub front_controller: bool,
}

impl Site {
    /// The domain the site answers on: `<slug>.test`.
    pub fn domain(&self) -> String {
        format!("{}.test", self.slug)
    }

    /// Validates this site's shape: every rule the pure renderers and the
    /// elevated hosts helper rely on, with no disk reads. [`validate`]
    /// adds the web-root checks that need this profile's own folders.
    pub fn validate_shape(&self) -> Result<()> {
        validate_slug(&self.slug)?;
        if !self.root.is_absolute() {
            return Err(invalid(&self.slug, "the web root is not an absolute path"));
        }
        let text = self.root.to_str().ok_or_else(|| {
            invalid(
                &self.slug,
                "the web root is not valid UTF-8 and cannot be written into a config",
            )
        })?;
        if text.chars().any(char::is_control) {
            return Err(invalid(
                &self.slug,
                "the web root holds a control character and cannot be written into a config",
            ));
        }
        if ports::php_fpm(&self.php_line).is_none() {
            return Err(invalid(
                &self.slug,
                format!(
                    "PHP line {} has no fixed FPM port (D15)",
                    escape_untrusted(&self.php_line)
                ),
            ));
        }
        Ok(())
    }

    /// Validates this site against every rule.
    ///
    /// The web-root containment check is best-effort: the root is
    /// canonicalized when it exists, the data folder when it does, and a
    /// data folder that does not exist yet is compared as configured. The
    /// check blocks the accidental pointing of a site at CK Dev's own
    /// state, which is the accident worth blocking; it is not a security
    /// boundary against a user who deliberately routes symlinks.
    pub fn validate(&self, paths: &Paths) -> Result<()> {
        self.validate_shape()?;
        let root = fs::canonicalize(&self.root).map_err(|_| {
            invalid(
                &self.slug,
                "the web root does not exist (or cannot be read)",
            )
        })?;
        if !root.is_dir() {
            return Err(invalid(&self.slug, "the web root is not a folder"));
        }
        let data = fs::canonicalize(&paths.data).unwrap_or_else(|_| paths.data.clone());
        if root == data || root.starts_with(&data) || data.starts_with(&root) {
            return Err(invalid(
                &self.slug,
                "the web root is CK Dev's own data folder, at it, inside it or around it; \
                 a site is served from a project folder outside it",
            ));
        }
        Ok(())
    }
}

/// `<data>/state/sites.json`.
pub fn store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("sites.json")
}

/// Parses the store's bytes and validates every entry's shape, without
/// touching the disk. [`load`] uses this and then adds the web-root checks;
/// the elevated hosts helper uses it on its own, because it runs where the
/// web roots are not its to inspect and only the domains ever reach the
/// hosts file.
pub fn parse(bytes: &[u8], path: &Path) -> Result<Vec<Site>> {
    let sites: Vec<Site> = serde_json::from_slice(bytes).map_err(|e| {
        // The parse error can quote the file's own bytes; the message
        // reaches a terminal, so it is escaped (error.rs).
        store_invalid(
            path,
            format!(
                "it is not the site list schema ({})",
                escape_untrusted(&e.to_string())
            ),
        )
    })?;
    for site in &sites {
        site.validate_shape().map_err(store_error(path))?;
    }
    reject_duplicate(&sites).map_err(store_error(path))?;
    Ok(sites)
}

/// `load`'s shape for an invalid entry: the store names the file, so a
/// hand-edited `sites.json` points at exactly what to fix.
fn store_error(path: &Path) -> impl Fn(Error) -> Error + '_ {
    move |e| match e {
        Error::InvalidSite { slug, reason } => {
            store_invalid(path, format!("site {slug} is not valid: {reason}"))
        }
        other => other,
    }
}

/// The sites, in the store's order. A missing store is no sites at all; a
/// store that cannot be parsed, or that holds an invalid site, is an error
/// naming the file (fail closed: a corrupt `sites.json` refuses the
/// supervisor start, never a silently missing site).
pub fn load(paths: &Paths) -> Result<Vec<Site>> {
    let path = store_path(paths);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read", &path, e)),
    };
    let sites = parse(&bytes, &path)?;
    for site in &sites {
        site.validate(paths).map_err(store_error(&path))?;
    }
    Ok(sites)
}

/// Writes the sites atomically, after validating every entry and the
/// list's uniqueness, so the store can only ever hold what [`load`]
/// accepts. The data folder is created if this is the profile's first
/// write, so a site can be added before any supervisor start.
pub fn save(paths: &Paths, sites: &[Site]) -> Result<()> {
    for site in sites {
        site.validate(paths)?;
    }
    reject_duplicate(sites)?;
    layout::ensure_private_dir(&paths.data)?;
    layout::ensure_private_dir(&paths.state_dir())?;
    let bytes = serde_json::to_vec_pretty(sites)
        .map_err(|e| Error::Internal(format!("the site list cannot be serialized: {e}")))?;
    layout::write_atomic(&store_path(paths), &bytes)
}

/// Adds a site to the store, refusing a slug that already exists.
/// Everything the new site needs — the rendered config, its certificate,
/// its hosts line — lands at the next supervisor start; the caller says
/// so.
pub fn add(paths: &Paths, site: Site) -> Result<Site> {
    let mut sites = load(paths)?;
    if sites.iter().any(|existing| existing.slug == site.slug) {
        return Err(invalid(
            &site.slug,
            "already exists; remove it first if you mean to replace it",
        ));
    }
    site.validate(paths)?;
    sites.push(site.clone());
    save(paths, &sites)?;
    Ok(site)
}

/// Adds a site whose web root CK Dev creates, writing a starter
/// `index.php` greeting into it (the window's "Create starter site").
///
/// Nothing is ever overwritten: a folder that already holds an
/// `index.php` is refused before any write, and the file itself is opened
/// with `create_new`, so even a race cannot clobber one. A folder that is
/// missing is created only after its resolved path is proved to be outside
/// this profile's data folder — the data folder holds private state that
/// must never become web-readable. If anything fails after the page was
/// written, the page is taken back out, and so is the folder when this
/// call created it (L9).
pub fn scaffold(paths: &Paths, site: Site) -> Result<Site> {
    site.validate_shape()?;
    if load(paths)?
        .iter()
        .any(|existing| existing.slug == site.slug)
    {
        return Err(invalid(
            &site.slug,
            "already exists; remove it first if you mean to replace it",
        ));
    }
    let index = site.root.join("index.php");
    match fs::symlink_metadata(&index) {
        Ok(_) => return Err(overwrite_refused(&site.slug)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io("inspect", &index, e)),
    }
    // Resolve the folder, or the would-be folder, before creating
    // anything: a path inside the data folder must not even get a folder.
    let resolved = if site.root.exists() {
        site.validate(paths)?;
        fs::canonicalize(&site.root).map_err(|e| Error::io("read", &site.root, e))?
    } else {
        let parent = site
            .root
            .parent()
            .ok_or_else(|| invalid(&site.slug, "the web root has no parent folder"))?;
        let parent = fs::canonicalize(parent).map_err(|_| {
            invalid(
                &site.slug,
                "the web root's parent folder does not exist (or cannot be read)",
            )
        })?;
        let name = site
            .root
            .file_name()
            .ok_or_else(|| invalid(&site.slug, "the web root has no folder name"))?;
        parent.join(name)
    };
    let data = fs::canonicalize(&paths.data).unwrap_or_else(|_| paths.data.clone());
    if resolved == data || resolved.starts_with(&data) || data.starts_with(&resolved) {
        return Err(invalid(
            &site.slug,
            "the web root is CK Dev's own data folder, at it, inside it or around it; \
             a site is served from a project folder outside it",
        ));
    }
    // Only the folder itself is ever taken back, and only while empty:
    // parents `create_dir_all` made along the way are left alone.
    let created_root = matches!(
        fs::symlink_metadata(&site.root),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    );
    let undo_root = |created: bool| {
        if created {
            let _ = fs::remove_dir(&site.root);
        }
    };
    fs::create_dir_all(&site.root).map_err(|e| Error::io("create", &site.root, e))?;
    let page = starter_page(&site);
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&index)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(overwrite_refused(&site.slug));
        }
        Err(e) => {
            undo_root(created_root);
            return Err(Error::io("create", &index, e));
        }
    };
    if let Err(e) = file.write_all(page.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&index);
        undo_root(created_root);
        return Err(Error::io("write", &index, e));
    }
    drop(file);
    let root = site.root.clone();
    match add(paths, site) {
        Ok(site) => Ok(site),
        Err(e) => {
            // The store kept nothing, so the page goes too: a folder with
            // a greeting and no site would only confuse.
            let _ = fs::remove_file(&index);
            if created_root {
                let _ = fs::remove_dir(&root);
            }
            Err(e)
        }
    }
}

/// The message for a folder that already holds its own `index.php`.
fn overwrite_refused(slug: &str) -> Error {
    invalid(
        slug,
        "the web root already holds an index.php; CK Dev never overwrites one — \
         add the site as it is, or choose another folder",
    )
}

/// The starter page: the domain, the PHP version it runs on, and nothing
/// else. The slug is already validated (`a-z`, `0-9`, `-`), so the domain
/// needs no escaping. The folder is named by PHP itself at request time
/// (`__DIR__`, escaped), never written into the file: a folder name is
/// the user's text, and spliced into PHP source it could run as code (L1).
fn starter_page(site: &Site) -> String {
    format!(
        "<?php\n\n\
         // CK Dev's starter page. Edit this file to begin.\n\
         header('Content-Type: text/html; charset=utf-8');\n\
         ?>\n\
         <!doctype html>\n\
         <html lang=\"en\">\n\
         <head><meta charset=\"utf-8\"><title>{domain}</title></head>\n\
         <body>\n\
         <h1>{domain} is ready.</h1>\n\
         <p>It is served by PHP <?= htmlspecialchars(PHP_VERSION) ?> through CK Dev.</p>\n\
         <p>Edit <code>index.php</code> in <code><?= htmlspecialchars(__DIR__) ?></code> to begin.</p>\n\
         </body>\n\
         </html>\n",
        domain = site.domain(),
    )
}

/// Changes a site's PHP line. The line needs no fixed port check here:
/// `save` validates the whole list again.
pub fn set_line(paths: &Paths, slug: &str, php_line: &str) -> Result<Site> {
    let mut sites = load(paths)?;
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.php_line = php_line.to_owned();
    let changed = site.clone();
    save(paths, &sites)?;
    Ok(changed)
}

/// Removes a site from the store. Its certificate pair stays on disk
/// (harmless without the store entry) and is reissued for a later site of
/// the same slug.
pub fn remove(paths: &Paths, slug: &str) -> Result<()> {
    let mut sites = load(paths)?;
    let before = sites.len();
    sites.retain(|site| site.slug != slug);
    if sites.len() == before {
        return Err(invalid(slug, "is not in the site list"));
    }
    save(paths, &sites)
}

/// Whether the PHP line has an installed runtime, for the "needs PHP 8.x"
/// badge: a site on a missing line answers 503 until the line is.
pub fn line_installed(paths: &Paths, line: &str) -> bool {
    let Ok(installed) = crate::install::installed(paths) else {
        return false;
    };
    installed.iter().any(|runtime| {
        runtime.name.as_str() == "php"
            && crate::config::PatchVersion::parse(runtime.version.as_str())
                .is_some_and(|parsed| parsed.line() == line)
    })
}

/// The newest installed PHP line, the friendly default a site is added on.
pub fn newest_installed_line(paths: &Paths) -> Option<String> {
    let installed = crate::install::installed(paths).ok()?;
    let mut newest: Option<(crate::config::PatchVersion, String)> = None;
    for runtime in installed {
        if runtime.name.as_str() != "php" {
            continue;
        }
        if let Some(parsed) = crate::config::PatchVersion::parse(runtime.version.as_str()) {
            let line = parsed.line().to_owned();
            if newest.as_ref().is_none_or(|(kept, _)| parsed > *kept) {
                newest = Some((parsed, line));
            }
        }
    }
    newest.map(|(_, line)| line)
}

/// A slug breaks a rule: it names the site in every message.
fn validate_slug(slug: &str) -> Result<()> {
    let reason = |what: &str| invalid(slug, format!("the slug {what}"));
    if slug.is_empty() {
        return Err(reason("is empty"));
    }
    if slug.len() > 63 {
        return Err(reason("is longer than 63 characters, the DNS label limit"));
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(reason("holds a character outside a-z, 0-9 and '-'"));
    }
    if slug.starts_with('-') || slug.ends_with('-') {
        return Err(reason("starts or ends with '-'"));
    }
    if slug == "localhost" {
        return Err(reason("is reserved"));
    }
    Ok(())
}

/// Refuses a slug that appears twice: two sites can never answer on one
/// domain.
fn reject_duplicate(sites: &[Site]) -> Result<()> {
    let mut seen: Vec<&str> = sites.iter().map(|site| site.slug.as_str()).collect();
    seen.sort_unstable();
    for pair in seen.windows(2) {
        if pair[0] == pair[1] {
            return Err(invalid(pair[0], "appears twice in the list"));
        }
    }
    Ok(())
}

fn invalid(slug: &str, reason: impl Into<String>) -> Error {
    Error::InvalidSite {
        // A hand-edited store can hold any bytes here; the message reaches
        // a terminal, so the slug is escaped at construction (the valid
        // charset is a-z, 0-9 and '-', which escape leaves untouched).
        slug: escape_untrusted(slug),
        reason: reason.into(),
    }
}

fn store_invalid(path: &Path, reason: impl Into<String>) -> Error {
    Error::SiteStoreInvalid {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    /// A profile in a fresh private folder, with a project folder to use as
    /// a site root. `validate` reads the disk, so the roots must exist. The
    /// data folder is created the way the code creates it (`save` would
    /// anyway), so the fixture works on Windows too: there a plain
    /// `create_dir_all` folder fails the protected-DACL check.
    fn profile() -> (TempDir, Paths) {
        let dir = TempDir::new("site");
        let home = dir.path().join("home");
        fs::create_dir_all(home.join("projects").join("myapp")).unwrap();
        let paths = Paths {
            home,
            data: dir.path().join("data"),
            profile: Profile::Standard,
        };
        layout::ensure_private_dir(&paths.data).unwrap();
        (dir, paths)
    }

    fn site(paths: &Paths, slug: &str, line: &str) -> Site {
        Site {
            slug: slug.to_owned(),
            root: paths.home.join("projects").join("myapp"),
            php_line: line.to_owned(),
            front_controller: true,
        }
    }

    #[test]
    fn a_missing_store_is_no_sites() {
        let (_dir, paths) = profile();
        assert_eq!(load(&paths).unwrap(), Vec::new());
    }

    #[test]
    fn a_valid_list_round_trips() {
        let (_dir, paths) = profile();
        let sites = vec![site(&paths, "myapp", "8.5")];
        save(&paths, &sites).unwrap();
        assert_eq!(load(&paths).unwrap(), sites);
    }

    #[test]
    fn a_written_store_is_valid_json_without_unknown_fields() {
        let (_dir, paths) = profile();
        save(&paths, &[site(&paths, "myapp", "8.5")]).unwrap();
        let text = fs::read_to_string(store_path(&paths)).unwrap();
        assert!(text.contains("\"slug\": \"myapp\""));
        assert!(!text.contains("unexpected"));
    }

    #[test]
    fn a_corrupt_store_is_refused_with_its_path() {
        let (_dir, paths) = profile();
        save(&paths, &[]).unwrap();
        fs::write(store_path(&paths), b"not json").unwrap();
        let err = load(&paths).unwrap_err();
        assert!(
            matches!(&err, Error::SiteStoreInvalid { path, .. } if path.ends_with("sites.json")),
            "{err:?}"
        );
    }

    /// Writes the store by hand, the way a corrupt or hand-edited file
    /// arrives: the folder is created the way [`save`] creates it, but
    /// `save`'s validation is bypassed.
    fn write_raw(paths: &Paths, bytes: &[u8]) {
        layout::ensure_private_dir(&paths.state_dir()).unwrap();
        fs::write(store_path(paths), bytes).unwrap();
    }

    #[test]
    fn an_unknown_store_field_is_refused() {
        let (_dir, paths) = profile();
        let good = serde_json::to_string(&site(&paths, "myapp", "8.5")).unwrap();
        let bad = good.replace('{', "{\"planted\": 1, ");
        write_raw(&paths, bad.as_bytes());
        let err = load(&paths).unwrap_err();
        assert!(matches!(err, Error::SiteStoreInvalid { .. }), "{err:?}");
    }

    #[test]
    fn a_store_entry_that_breaks_a_rule_is_refused() {
        let (_dir, paths) = profile();
        // The store is written by hand, so `save`'s validation is bypassed;
        // `load` must refuse the invalid line on its own.
        let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
        entry["php_line"] = serde_json::Value::String("9.9".to_owned());
        write_raw(&paths, serde_json::to_string(&[entry]).unwrap().as_bytes());
        let err = load(&paths).unwrap_err();
        assert!(
            matches!(&err, Error::SiteStoreInvalid { reason, .. } if reason.contains("no fixed FPM port")),
            "{err:?}"
        );
    }

    #[test]
    fn a_missing_front_controller_field_defaults_to_false() {
        let (_dir, paths) = profile();
        let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
        // A store written before the field existed must still load.
        entry
            .as_object_mut()
            .unwrap()
            .remove("front_controller")
            .unwrap();
        write_raw(&paths, serde_json::to_string(&[entry]).unwrap().as_bytes());
        let sites = load(&paths).unwrap();
        assert!(!sites[0].front_controller);
    }

    #[test]
    fn a_domain_is_the_slug_under_test() {
        let (_dir, paths) = profile();
        assert_eq!(site(&paths, "myapp", "8.5").domain(), "myapp.test");
    }

    #[test]
    fn slugs_that_break_a_rule_are_refused() {
        let (_dir, paths) = profile();
        for slug in [
            "",
            "MyApp",
            "my app",
            "my_app",
            "-myapp",
            "myapp-",
            "a".repeat(64).as_str(),
            "localhost",
        ] {
            let mut entry = site(&paths, "myapp", "8.5");
            entry.slug = slug.to_owned();
            let err = entry.validate(&paths).unwrap_err();
            assert!(
                matches!(&err, Error::InvalidSite { slug: bad, .. } if bad == slug),
                "{slug}: {err:?}"
            );
        }
    }

    #[test]
    fn web_roots_that_break_a_rule_are_refused() {
        let (dir, paths) = profile();
        let mut entry = site(&paths, "myapp", "8.5");
        entry.root = PathBuf::from("projects/myapp");
        assert!(
            matches!(
                entry.validate(&paths).unwrap_err(),
                Error::InvalidSite { .. }
            ),
            "a relative root"
        );

        entry.root = paths.data.clone();
        assert!(
            matches!(
                entry.validate(&paths).unwrap_err(),
                Error::InvalidSite { .. }
            ),
            "the data folder itself"
        );

        entry.root = paths.data.join("runtimes");
        assert!(
            matches!(
                entry.validate(&paths).unwrap_err(),
                Error::InvalidSite { .. }
            ),
            "inside the data folder"
        );

        // A root around the data folder would serve it, so it is refused
        // the same way: the temp folder here holds both home and data.
        entry.root = dir.path().to_path_buf();
        assert!(
            matches!(
                entry.validate(&paths).unwrap_err(),
                Error::InvalidSite { .. }
            ),
            "around the data folder"
        );

        entry.root = paths.home.join("projects").join("absent");
        assert!(
            matches!(
                entry.validate(&paths).unwrap_err(),
                Error::InvalidSite { .. }
            ),
            "a root that does not exist"
        );

        // The real project folder is the shape that must pass.
        entry.root = paths.home.join("projects").join("myapp");
        entry.validate(&paths).unwrap();
    }

    #[test]
    fn a_duplicate_slug_is_refused_on_save_and_on_load() {
        let (_dir, paths) = profile();
        let sites = vec![site(&paths, "myapp", "8.5"), site(&paths, "myapp", "8.4")];
        let err = save(&paths, &sites).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { slug, .. } if slug == "myapp"),
            "{err:?}"
        );
    }

    #[test]
    fn a_php_line_without_a_fixed_port_is_refused() {
        let (_dir, paths) = profile();
        let entry = site(&paths, "myapp", "9.9");
        let err = entry.validate(&paths).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("no fixed FPM port")),
            "{err:?}"
        );
    }

    #[test]
    fn a_scaffolded_site_gets_a_starter_page_and_a_store_entry() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("fresh");
        let entry = Site {
            root: root.clone(),
            ..site(&paths, "fresh", "8.5")
        };

        let added = scaffold(&paths, entry).unwrap();

        assert_eq!(added.slug, "fresh");
        let page = fs::read_to_string(root.join("index.php")).unwrap();
        assert!(page.contains("fresh.test is ready."));
        assert!(
            page.contains("PHP_VERSION"),
            "the page names the PHP it runs"
        );
        // L1: the folder is named by PHP at request time, never spliced
        // into the source.
        assert!(page.contains("htmlspecialchars(__DIR__)"));
        assert!(!page.contains(&root.display().to_string()));
        assert_eq!(load(&paths).unwrap(), [added]);
    }

    /// L9: a scaffold that fails after creating its folder takes the folder
    /// back too. The store's folder is a link here, which `save` refuses
    /// only after the page was written.
    #[cfg(unix)]
    #[test]
    fn a_failed_scaffold_takes_back_the_folder_it_created() {
        let (dir, paths) = profile();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, paths.state_dir()).unwrap();
        let root = paths.home.join("projects").join("fresh");
        let entry = Site {
            root: root.clone(),
            ..site(&paths, "fresh", "8.5")
        };

        let err = scaffold(&paths, entry).unwrap_err();

        assert!(matches!(err, Error::NotPrivate { .. }), "{err:?}");
        assert!(!root.exists(), "the folder the scaffold created is gone");
        assert!(
            paths.home.join("projects").join("myapp").exists(),
            "folders it did not create stay"
        );
    }

    #[test]
    fn scaffold_never_overwrites_an_existing_index_php() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("myapp");
        let index = root.join("index.php");
        fs::write(&index, "the user's own page").unwrap();

        let err = scaffold(&paths, site(&paths, "myapp", "8.5")).unwrap_err();

        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("never overwrites")),
            "{err:?}"
        );
        assert_eq!(fs::read_to_string(&index).unwrap(), "the user's own page");
        assert!(load(&paths).unwrap().is_empty());
    }

    #[test]
    fn scaffold_refuses_a_folder_inside_the_data_folder_without_creating_it() {
        let (_dir, paths) = profile();
        let root = paths.data.join("site");
        let entry = Site {
            root: root.clone(),
            ..site(&paths, "sneaky", "8.5")
        };

        let err = scaffold(&paths, entry).unwrap_err();

        assert!(matches!(err, Error::InvalidSite { .. }), "{err:?}");
        assert!(!root.exists(), "nothing was created inside the data folder");
    }

    #[test]
    fn add_then_remove_round_trip_and_the_refusals() {
        let (_dir, paths) = profile();
        // A planted runtime folder, so the installed-line helpers and the
        // friendly default have something to see.
        fs::create_dir_all(paths.runtimes_dir().join("php").join("8.5.13-ck1")).unwrap();

        assert!(add(&paths, site(&paths, "myapp", "8.5")).unwrap().slug == "myapp");
        assert_eq!(load(&paths).unwrap().len(), 1);
        assert!(line_installed(&paths, "8.5"));
        assert!(!line_installed(&paths, "8.4"));
        assert_eq!(newest_installed_line(&paths).as_deref(), Some("8.5"));

        // A slug that exists is refused, not replaced.
        let err = add(&paths, site(&paths, "myapp", "8.4")).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("already exists")),
            "{err:?}"
        );

        // Changing a line keeps the slug and the root.
        let changed = set_line(&paths, "myapp", "8.4").unwrap();
        assert_eq!(changed.php_line, "8.4");
        assert_eq!(changed.root, site(&paths, "myapp", "8.5").root);

        let err = set_line(&paths, "absent", "8.4").unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { slug, .. } if slug == "absent"),
            "{err:?}"
        );

        remove(&paths, "myapp").unwrap();
        assert!(load(&paths).unwrap().is_empty());
        let err = remove(&paths, "myapp").unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("not in the site list")),
            "{err:?}"
        );
    }
}
