//! The user's sites: a site directory, the running directory inside it
//! that is served, and a PHP line each (D11, D35).
//!
//! A site is explicit state in `<data>/state/sites.json`, written atomically
//! like every other state file. Nothing here starts services or touches the
//! hosts file: [`config`](crate::config) renders what each site is served
//! by, and the hosts block renders from this same list.
//!
//! Validation fails closed. A site that breaks any rule is refused with its
//! slug in the message; a store that cannot be parsed, or whose entries
//! break a shape rule, is refused with its path, because a corrupt
//! `sites.json` refusing the supervisor start is better than a silently
//! missing site. A missing store is simply no sites.
//!
//! What the disk says about a stored site's folders never refuses the
//! store: a folder that is missing, a running directory that leads out of
//! its site directory through a link, a folder at or inside CK Dev's data
//! folder, or a path holding a `$` makes that one site answer 503 while
//! every other site keeps serving ([`FolderProblem`] names why), and the
//! site can still be changed or removed. Adding a site, or changing its folders, requires
//! the folders to exist and pass every rule.

use std::{fs, io, io::Write as _, path::Path, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, escape_untrusted};
use crate::layout;
use crate::paths::Paths;
use crate::ports;

pub mod rewrite;
pub mod startup;

pub use rewrite::Rewrite;
pub use startup::Startup;

/// One site: a slug, a site directory anywhere on disk, the running
/// directory inside it that is served, the PHP minor line it is served on,
/// what it does with a request's URL, and whether it answers over HTTPS
/// too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredSite")]
pub struct Site {
    /// The domain label: the site answers at `<slug>.test`.
    pub slug: String,
    /// The site directory: a folder the user chose. Neither it nor the
    /// running directory is ever served from CK Dev's own data folder, at
    /// it, inside it or around it: the data folder holds private files (the
    /// catalog state, the certificate key) that must not become
    /// web-readable by pointing a site there. Such a site is refused when
    /// added and not served when stored.
    pub root: PathBuf,
    /// The PHP minor line, pinned by the site's owner (D11): `"8.5"`. A
    /// line that is not installed yet answers 503 until it is, because a
    /// line with a fixed FPM port (D15) is always a valid choice.
    pub php_line: String,
    /// The URL rewrite rules of the site's server block (D51).
    pub rewrite: Rewrite,
    /// The running directory: the folder inside `root` that is served,
    /// relative and `/`-separated (`"public"`). Empty serves `root` itself,
    /// which is what a store written before the field existed means.
    pub web_dir: String,
    /// Whether the site gets a certificate and answers over HTTPS too.
    pub https: bool,
    /// The Node major the terminal commands run in the site's folders
    /// (`"22"`), when the user chose one; no Node process is started for a
    /// site. Left out of the store while unset, so a store that never had
    /// one is written back byte for byte and stays readable by app
    /// versions before the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The site's start-up command, which the engine runs beside its
    /// services. Left out of the store while unset, as `node` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<Startup>,
}

/// A site as a store holds it, older forms included: `front_controller` is
/// what `rewrite` replaced, and a site never has both.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredSite {
    slug: String,
    root: PathBuf,
    php_line: String,
    rewrite: Option<Rewrite>,
    front_controller: Option<bool>,
    #[serde(default)]
    web_dir: String,
    #[serde(default = "https_default")]
    https: bool,
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    startup: Option<Startup>,
}

impl TryFrom<StoredSite> for Site {
    type Error = &'static str;

    fn try_from(stored: StoredSite) -> std::result::Result<Self, Self::Error> {
        let rewrite = match (stored.rewrite, stored.front_controller) {
            (Some(_), Some(_)) => return Err("a site has both rewrite and front_controller"),
            (Some(rewrite), None) => rewrite,
            (None, Some(true)) => Rewrite::FrontController,
            (None, _) => Rewrite::CleanUrls,
        };
        Ok(Self {
            slug: stored.slug,
            root: stored.root,
            php_line: stored.php_line,
            rewrite,
            web_dir: stored.web_dir,
            https: stored.https,
            node: stored.node,
            startup: stored.startup,
        })
    }
}

/// A store written before the `https` field existed served every site
/// over HTTPS, so a missing field keeps that.
const fn https_default() -> bool {
    true
}

/// What [`detect`] finds in a project folder, to prefill the Add-site
/// form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Detect {
    /// The folder's first-level subfolders, sorted by name: the choices
    /// for the running directory.
    pub subfolders: Vec<String>,
    /// The suggested running directory, `None` for the folder itself.
    pub web_dir: Option<String>,
    /// The suggested URL rewrite preset's id.
    pub rewrite: &'static str,
}

impl Site {
    /// The domain the site answers on: `<slug>.test`.
    pub fn domain(&self) -> String {
        format!("{}.test", self.slug)
    }

    /// The folder that is served: `root` joined with each `/`-separated
    /// part of `web_dir`, or `root` itself when `web_dir` is empty (a
    /// plain `join("")` would add a trailing separator to the rendered
    /// path).
    pub fn web_root(&self) -> PathBuf {
        let mut path = self.root.clone();
        if !self.web_dir.is_empty() {
            for part in self.web_dir.split('/') {
                path.push(part);
            }
        }
        path
    }

    /// Validates this site's shape: every rule the pure renderers and the
    /// elevated hosts helper rely on, with no disk reads. [`validate`]
    /// adds the folder checks that need the disk and this profile's own
    /// folders.
    pub fn validate_shape(&self) -> Result<()> {
        validate_slug(&self.slug)?;
        if !self.root.is_absolute() {
            return Err(invalid(
                &self.slug,
                "the site directory is not an absolute path",
            ));
        }
        let text = self.root.to_str().ok_or_else(|| {
            invalid(
                &self.slug,
                "the site directory is not valid UTF-8 and cannot be written into a config",
            )
        })?;
        if text.chars().any(char::is_control) {
            return Err(invalid(
                &self.slug,
                "the site directory holds a control character and cannot be written into a config",
            ));
        }
        validate_web_dir(&self.slug, &self.web_dir)?;
        if let Rewrite::Custom { rules } = &self.rewrite {
            rewrite::check(rules)
                .map_err(|e| invalid(&self.slug, format!("the URL rewrite rules: {e}")))?;
        }
        if let Some(major) = &self.node
            && !is_node_major(major)
        {
            return Err(invalid(
                &self.slug,
                format!(
                    "the Node version {} is not a major such as 22",
                    escape_untrusted(major)
                ),
            ));
        }
        if let Some(reason) = self.startup.as_ref().and_then(Startup::problem) {
            return Err(invalid(&self.slug, reason));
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

    /// Validates this site against every rule, with both folders required
    /// to exist: the check for adding a site or changing its folders, so a
    /// typo is caught while the user is still looking at it. Only the site
    /// being written is checked this way; the others in the store keep
    /// their shape check, so one broken site never blocks the rest.
    ///
    /// The containment checks are best-effort: the folders are
    /// canonicalized, and so is the data folder when it exists (one that
    /// does not exist yet is compared as configured). They block the
    /// accidental pointing of a site at CK Dev's own state, or a running
    /// directory that leads out of its site directory through a link; they
    /// are not a security boundary against a user who deliberately swaps
    /// links after the check.
    pub fn validate(&self, paths: &Paths) -> Result<()> {
        self.validate_servable()?;
        match self.folder_problem(paths) {
            None => Ok(()),
            Some(reason) => Err(invalid(&self.slug, reason)),
        }
    }

    /// The shape check plus the `$` rule, with no disk reads: what a site
    /// must pass before CK Dev creates or chooses its folders.
    fn validate_servable(&self) -> Result<()> {
        self.validate_shape()?;
        match self.dollar_problem() {
            None => Ok(()),
            Some(reason) => Err(invalid(&self.slug, reason)),
        }
    }

    /// Whether the site is served right now: both folders exist, are
    /// folders and pass every folder rule. Otherwise it answers 503
    /// ([`folder_problem`](Self::folder_problem) says why), and every
    /// other site still serves.
    pub fn folders_ready(&self, paths: &Paths) -> bool {
        self.folder_check(paths).is_none()
    }

    /// Why the site is not served, in words, `None` when it is: a folder
    /// that is missing or not a folder, a path with a `$`, a running
    /// directory that leads out of the site directory through a link, or a
    /// folder at, inside or around CK Dev's data folder.
    pub fn folder_problem(&self, paths: &Paths) -> Option<&'static str> {
        self.folder_check(paths).map(|(_, reason)| reason)
    }

    /// Which rule keeps the site from being served, `None` when it is
    /// served: what the window shows next to a site that answers 503.
    pub fn folder_problem_kind(&self, paths: &Paths) -> Option<FolderProblem> {
        self.folder_check(paths).map(|(kind, _)| kind)
    }

    /// The folder rules, in order, with the rule broken and its message.
    /// The site directory is checked against the data folder as configured
    /// even when it is missing, so a folder created there later never
    /// slips past.
    fn folder_check(&self, paths: &Paths) -> Option<(FolderProblem, &'static str)> {
        use FolderProblem::{InsideData, LinksOutside, Missing};
        if let Some(reason) = self.dollar_problem() {
            return Some((FolderProblem::Dollar, reason));
        }
        let Ok(root) = fs::canonicalize(&self.root) else {
            if !outside_data(&self.root, paths) {
                return Some((InsideData, DATA_FOLDER));
            }
            return Some((
                Missing,
                "the site directory does not exist (or cannot be read)",
            ));
        };
        if !outside_data(&root, paths) {
            return Some((InsideData, DATA_FOLDER));
        }
        if !root.is_dir() {
            return Some((Missing, "the site directory is not a folder"));
        }
        let Ok(web) = fs::canonicalize(self.web_root()) else {
            return Some((
                Missing,
                "the running directory does not exist (or cannot be read)",
            ));
        };
        if !web.starts_with(&root) {
            return Some((
                LinksOutside,
                "the running directory leads outside the site directory (through a link)",
            ));
        }
        if !outside_data(&web, paths) {
            return Some((InsideData, DATA_FOLDER));
        }
        if !web.is_dir() {
            return Some((Missing, "the running directory is not a folder"));
        }
        None
    }

    /// Nginx reads `$` in a `root` as a variable and has no escape for it,
    /// so a site whose served path holds one is never written into the
    /// config.
    fn dollar_problem(&self) -> Option<&'static str> {
        if self.root.to_string_lossy().contains('$') {
            return Some(
                "the site directory's path holds a '$', which Nginx would read as a variable; \
                 choose a folder without one",
            );
        }
        if self.web_dir.contains('$') {
            return Some(
                "the running directory holds a '$', which Nginx would read as a variable; \
                 choose a folder without one",
            );
        }
        None
    }
}

/// Which folder rule keeps a stored site from being served (D35). The site
/// answers 503 with a fixed text either way; the window and `ck site list`
/// name the rule, so the user knows what to fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderProblem {
    /// The site directory or the running directory is missing, cannot be
    /// read, or is not a folder.
    Missing,
    /// The running directory leads out of the site directory through a
    /// link.
    LinksOutside,
    /// A folder is CK Dev's data folder, inside it or around it.
    InsideData,
    /// A path holds a `$`, which Nginx would read as a variable.
    Dollar,
}

/// Why a folder at, inside or around the data folder is not served.
const DATA_FOLDER: &str = "the site's folder is CK Dev's own data folder, at it, inside it or \
                           around it; a site is served from a project folder outside it";

/// The data-folder rule for one of a site's folders: never the data
/// folder, inside it or around it. Compared with the data folder both
/// canonicalized and as configured, so a missing site folder named by its
/// configured path is caught too.
fn outside_data(folder: &Path, paths: &Paths) -> bool {
    let canonical = fs::canonicalize(&paths.data).unwrap_or_else(|_| paths.data.clone());
    [&canonical, &paths.data]
        .iter()
        .all(|data| !folder.starts_with(data) && !data.starts_with(folder))
}

/// The running directory's shape (D35): empty, or relative `/`-separated
/// folder names. Nothing that could leave the site directory or change
/// meaning on another OS: no absolute path, no empty, `.` or `..` part
/// (so no leading, trailing or doubled `/`), no backslash, no control
/// character, and each part must be one plain path component on this OS
/// (a Windows drive prefix such as `C:` would replace the whole path when
/// joined, and is refused there; on Unix a `:` is an ordinary character).
fn validate_web_dir(slug: &str, web_dir: &str) -> Result<()> {
    if web_dir.is_empty() {
        return Ok(());
    }
    let reason = |what: &str| invalid(slug, format!("the running directory {what}"));
    if web_dir.chars().any(char::is_control) {
        return Err(reason("holds a control character"));
    }
    if web_dir.contains('\\') {
        return Err(reason("holds a backslash; separate folders with '/'"));
    }
    if web_dir.starts_with('/') || Path::new(web_dir).is_absolute() {
        return Err(reason(
            "is an absolute path; it is a folder inside the site directory",
        ));
    }
    for part in web_dir.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(reason(
                "has an empty, '.' or '..' part; name folders inside the site directory",
            ));
        }
        let mut components = Path::new(part).components();
        let plain = matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(name)), None) if name == part
        );
        if !plain {
            return Err(reason("has a part that is not a plain folder name"));
        }
    }
    Ok(())
}

/// `<data>/state/sites.json`.
pub fn store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("sites.json")
}

/// Parses the store's bytes and validates every entry's shape, without
/// touching the disk. [`load`] reads the store through it; the elevated
/// hosts helper uses it on its own, because it runs where the site folders
/// are not its to inspect and only the domains ever reach the hosts file.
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
/// store that cannot be parsed, or whose entries break a shape rule, is an
/// error naming the file (fail closed: a corrupt `sites.json` refuses the
/// supervisor start, never a silently missing site). The disk is not
/// read: a site whose folders are missing or break a folder rule loads,
/// answers 503 ([`Site::folders_ready`]) and never stops
/// the other sites from serving or being changed.
pub fn load(paths: &Paths) -> Result<Vec<Site>> {
    let path = store_path(paths);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read", &path, e)),
    };
    parse(&bytes, &path)
}

/// Writes the sites atomically, after validating every entry's shape and
/// the list's uniqueness, so the store can only ever hold what [`load`]
/// accepts. The data folder is created if this is the profile's first
/// write, so a site can be added before any supervisor start.
///
/// The folders are not checked here, so a site whose project was moved
/// away, or that broke a folder rule, can still be changed or removed;
/// [`add`], [`scaffold`] and [`set_dirs`] check the folders of the site
/// they write with [`Site::validate`]. The terminal commands' scripts are
/// rewritten after the list (`launchers::refresh`).
pub fn save(paths: &Paths, sites: &[Site]) -> Result<()> {
    for site in sites {
        site.validate_shape()?;
    }
    reject_duplicate(sites)?;
    layout::ensure_private_dir(&paths.data)?;
    layout::ensure_private_dir(&paths.state_dir())?;
    let bytes = serde_json::to_vec_pretty(sites)
        .map_err(|e| Error::Internal(format!("the site list cannot be serialized: {e}")))?;
    layout::write_atomic(&store_path(paths), &bytes)?;
    // The `php` and `composer` commands embed the sites' lines. A failed
    // rewrite does not undo the saved list: the scripts are written again
    // at the next start or launch.
    let _ = crate::launchers::refresh(paths);
    Ok(())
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

/// Adds a site whose folders CK Dev creates, writing a starter `index.php`
/// greeting into its running directory (the window's "Create starter
/// site").
///
/// Nothing is ever overwritten: a running directory that already holds an
/// `index.php` is refused before any write, and the file itself is opened
/// with `create_new`, so even a race cannot clobber one. A site directory
/// that is missing is created only after its resolved path is proved to be
/// outside this profile's data folder — the data folder holds private
/// state that must never become web-readable. The running directory's
/// missing parts are created one at a time, never through a link, and the
/// page is written only after the whole site passes [`Site::validate`], so
/// it can never land outside the site directory. If anything fails, the
/// page is taken back out, and so is every folder this call created
/// (L9).
pub fn scaffold(paths: &Paths, site: Site) -> Result<Site> {
    site.validate_servable()?;
    if load(paths)?
        .iter()
        .any(|existing| existing.slug == site.slug)
    {
        return Err(invalid(
            &site.slug,
            "already exists; remove it first if you mean to replace it",
        ));
    }
    let index = site.web_root().join("index.php");
    match fs::symlink_metadata(&index) {
        Ok(_) => return Err(overwrite_refused(&site.slug)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io("inspect", &index, e)),
    }
    // Resolve the folder, or the would-be folder, before creating
    // anything: a path inside the data folder must not even get a folder.
    let resolved = if site.root.exists() {
        fs::canonicalize(&site.root).map_err(|e| Error::io("read", &site.root, e))?
    } else {
        let parent = site
            .root
            .parent()
            .ok_or_else(|| invalid(&site.slug, "the site directory has no parent folder"))?;
        let parent = fs::canonicalize(parent).map_err(|_| {
            invalid(
                &site.slug,
                "the site directory's parent folder does not exist (or cannot be read)",
            )
        })?;
        let name = site
            .root
            .file_name()
            .ok_or_else(|| invalid(&site.slug, "the site directory has no folder name"))?;
        parent.join(name)
    };
    if !outside_data(&resolved, paths) {
        return Err(invalid(&site.slug, DATA_FOLDER));
    }
    // Only folders this call made are ever taken back, deepest first, and
    // only while empty.
    let mut created: Vec<PathBuf> = Vec::new();
    let mut folder = site.root.clone();
    let parts = std::iter::once(None).chain(
        site.web_dir
            .split('/')
            .filter(|part| !part.is_empty())
            .map(Some),
    );
    for part in parts {
        if let Some(part) = part {
            folder.push(part);
        }
        match fs::symlink_metadata(&folder) {
            // A link inside the running directory may point anywhere
            // within the site directory, but nothing is created beneath
            // one that leads out of it.
            Ok(meta) if meta.file_type().is_symlink() && part.is_some() => {
                let inside = match (fs::canonicalize(&folder), fs::canonicalize(&site.root)) {
                    (Ok(target), Ok(root)) => target.starts_with(&root),
                    _ => false,
                };
                if !inside {
                    take_back(&created);
                    return Err(invalid(
                        &site.slug,
                        "the running directory leads outside the site directory (through a link)",
                    ));
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Err(e) = fs::create_dir(&folder) {
                    take_back(&created);
                    return Err(Error::io("create", &folder, e));
                }
                created.push(folder.clone());
            }
            Err(e) => {
                take_back(&created);
                return Err(Error::io("inspect", &folder, e));
            }
        }
    }
    if let Err(e) = site.validate(paths) {
        take_back(&created);
        return Err(e);
    }
    let page = starter_page(&site);
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&index)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            take_back(&created);
            return Err(overwrite_refused(&site.slug));
        }
        Err(e) => {
            take_back(&created);
            return Err(Error::io("create", &index, e));
        }
    };
    if let Err(e) = file.write_all(page.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&index);
        take_back(&created);
        return Err(Error::io("write", &index, e));
    }
    drop(file);
    match add(paths, site) {
        Ok(site) => Ok(site),
        Err(e) => {
            // The store kept nothing, so the page goes too: a folder with
            // a greeting and no site would only confuse.
            let _ = fs::remove_file(&index);
            take_back(&created);
            Err(e)
        }
    }
}

/// Removes the folders a scaffold created, deepest first. `remove_dir`
/// removes only an empty folder, so nothing the user put there goes.
fn take_back(created: &[PathBuf]) {
    for folder in created.iter().rev() {
        let _ = fs::remove_dir(folder);
    }
}

/// The message for a folder that already holds its own `index.php`.
fn overwrite_refused(slug: &str) -> Error {
    invalid(
        slug,
        "the running directory already holds an index.php; CK Dev never overwrites one — \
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

/// Chooses the Node major the terminal commands run in a site's folders
/// (`Some("22")`), or clears the choice (`None`). The major need not be
/// installed: until it is, `node` there says how to install it.
pub fn set_node(paths: &Paths, slug: &str, node: Option<&str>) -> Result<Site> {
    let mut sites = load(paths)?;
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.node = node.map(str::to_owned);
    let changed = site.clone();
    save(paths, &sites)?;
    Ok(changed)
}

/// Sets a site's start-up command, or clears it (`None`). Served from the
/// next engine start. Beyond the shape rules every load checks, the
/// command written here must not take a port of CK Dev's own services or
/// another site's command, nor a service id another site's command has;
/// those are checked only here, so a store a later release disagrees
/// with still loads, and the engine's port check refuses the start.
///
/// Windows is refused: a command there would need `cmd.exe` in a Job, and
/// its own decision.
pub fn set_startup(paths: &Paths, slug: &str, startup: Option<Startup>) -> Result<Site> {
    if cfg!(windows) && startup.is_some() {
        return Err(invalid(
            slug,
            "a start-up command is not supported on Windows yet",
        ));
    }
    let mut sites = load(paths)?;
    if !sites.iter().any(|site| site.slug == slug) {
        return Err(invalid(slug, "is not in the site list"));
    }
    if let Some(startup) = &startup {
        if let Some(reason) = startup.problem() {
            return Err(invalid(slug, reason));
        }
        let id = startup::service_id(slug)?;
        for other in sites.iter().filter(|site| site.slug != slug) {
            let Some(theirs) = &other.startup else {
                continue;
            };
            if startup::service_id(&other.slug)? == id {
                return Err(invalid(
                    slug,
                    format!(
                        "its start-up command would have the same service id as {}'s ({id}); \
                         rename one of the two sites",
                        other.slug
                    ),
                ));
            }
            if let Some(port) = startup.port
                && theirs.port == Some(port)
            {
                return Err(invalid(
                    slug,
                    format!("port {port} is already {}'s start-up port", other.slug),
                ));
            }
        }
        if let Some(port) = startup.port
            && ports::fixed().any(|fixed| fixed == port)
        {
            return Err(invalid(
                slug,
                format!("port {port} is one of CK Dev's own ports; choose another"),
            ));
        }
    }
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.startup = startup;
    let changed = site.clone();
    save(paths, &sites)?;
    Ok(changed)
}

/// Whether `text` is a Node major as a site stores it: 1 to 3 ASCII
/// digits with no leading zero, the shape the `node` launcher reads.
fn is_node_major(text: &str) -> bool {
    (1..=3).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && !text.starts_with('0')
}

/// Changes a site's directory and, when given, its running directory
/// (`None` keeps the stored one). Both must exist and pass every rule, as
/// when the site is added; `save` checks the whole list's shape again.
pub fn set_dirs(paths: &Paths, slug: &str, root: PathBuf, web_dir: Option<String>) -> Result<Site> {
    let mut sites = load(paths)?;
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.root = root;
    if let Some(web_dir) = web_dir {
        site.web_dir = web_dir;
    }
    let changed = site.clone();
    changed.validate(paths)?;
    save(paths, &sites)?;
    Ok(changed)
}

/// Turns a site's HTTPS on or off. Off never removes the CA (D35); the
/// change is served at the next engine start.
pub fn set_https(paths: &Paths, slug: &str, https: bool) -> Result<Site> {
    let mut sites = load(paths)?;
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.https = https;
    let changed = site.clone();
    save(paths, &sites)?;
    Ok(changed)
}

/// Changes what a site does with a request's URL. The change is served at
/// the next engine start; [`apply_site_rewrite`] also puts it into Nginx's
/// config while the engine runs.
///
/// [`apply_site_rewrite`]: crate::service::restart::apply_site_rewrite
pub fn set_rewrite(paths: &Paths, slug: &str, rewrite: Rewrite) -> Result<Site> {
    let (sites, changed) = rewritten(paths, slug, rewrite)?;
    save(paths, &sites)?;
    Ok(changed)
}

/// The site list with `slug`'s rewrite replaced, checked and not yet saved,
/// and the changed site.
pub(crate) fn rewritten(paths: &Paths, slug: &str, rewrite: Rewrite) -> Result<(Vec<Site>, Site)> {
    let mut sites = load(paths)?;
    let site = sites
        .iter_mut()
        .find(|site| site.slug == slug)
        .ok_or_else(|| invalid(slug, "is not in the site list"))?;
    site.rewrite = rewrite;
    site.validate_shape()?;
    let changed = site.clone();
    Ok((sites, changed))
}

/// The running directories [`detect`] suggests, in order: the first that
/// holds an `index.php` wins. The same names the Directories tab suggests
/// (D35).
const WEB_DIR_CANDIDATES: [&str; 6] = ["public", "web", "www", "htdocs", "public_html", "webroot"];
/// At most this many entries of the picked folder are read, so a huge
/// folder cannot stall the form.
const DETECT_SCAN_LIMIT: usize = 4096;
/// At most this many subfolders are offered as running directories.
const DETECT_LIST_LIMIT: usize = 200;

/// Reads a project folder the user picked, to suggest its running
/// directory and URL rewrite. Read-only and bounded: one
/// listing of the folder itself (links never followed, hidden folders,
/// names the running-directory rule would refuse and names with a `$`
/// left out) and a few `symlink_metadata` calls.
///
/// - The running directory is the first of `public`, `web`, `www`,
///   `htdocs`, `public_html` and `webroot` that is a real folder holding a
///   regular `index.php`; `None` serves the folder itself.
/// - The front-controller rewrite is suggested when the served folder
///   has an `index.php` and the project is a Composer, Laravel (`artisan`)
///   or Symfony (`symfony.lock`, `bin/console`) project: those route
///   unknown paths through `index.php`. Any other folder gets clean URLs,
///   because the fallback would hide a plain site's 404s.
pub fn detect(root: &Path) -> Result<Detect> {
    if !root.is_absolute() {
        return Err(Error::Internal(format!(
            "{} is not an absolute path",
            escape_untrusted(&root.display().to_string())
        )));
    }
    let mut subfolders = Vec::new();
    let entries = fs::read_dir(root).map_err(|e| Error::io("read", root, e))?;
    for entry in entries.take(DETECT_SCAN_LIMIT) {
        let entry = entry.map_err(|e| Error::io("read", root, e))?;
        // `DirEntry::file_type` does not follow links.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') || name.contains('$') || validate_web_dir("detect", &name).is_err()
        {
            continue;
        }
        subfolders.push(name);
    }
    subfolders.sort_unstable();
    subfolders.truncate(DETECT_LIST_LIMIT);

    // Links are never followed: a linked `public` or `index.php` is no
    // suggestion.
    fn is_file(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
    }
    fn is_dir(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
    }
    let web_dir = WEB_DIR_CANDIDATES
        .iter()
        .find(|name| is_dir(&root.join(name)) && is_file(&root.join(name).join("index.php")))
        .map(|name| (*name).to_owned());
    let served = match &web_dir {
        Some(name) => root.join(name),
        None => root.to_path_buf(),
    };
    let framework = ["composer.json", "artisan", "symfony.lock"]
        .iter()
        .any(|marker| is_file(&root.join(marker)))
        || is_file(&root.join("bin").join("console"));
    let rewrite = if framework && is_file(&served.join("index.php")) {
        Rewrite::FrontController
    } else {
        Rewrite::CleanUrls
    };
    Ok(Detect {
        subfolders,
        web_dir,
        rewrite: rewrite.preset_id(),
    })
}

/// Removes a site from the store and returns it, so the caller can stop
/// its start-up command ([`crate::service::restart::stop_removed`]). Its
/// certificate pair stays on disk (harmless without the store entry) and
/// is reissued for a later site of the same slug.
pub fn remove(paths: &Paths, slug: &str) -> Result<Site> {
    let mut sites = load(paths)?;
    let Some(index) = sites.iter().position(|site| site.slug == slug) else {
        return Err(invalid(slug, "is not in the site list"));
    };
    let removed = sites.remove(index);
    save(paths, &sites)?;
    Ok(removed)
}

/// Whether the PHP line has an installed runtime, for the "needs PHP 8.x"
/// badge: a site on a missing line answers 503 until the line is.
pub fn line_installed(paths: &Paths, line: &str) -> bool {
    let Ok(installed) = crate::install::installed(paths) else {
        return false;
    };
    installed.iter().any(|runtime| {
        runtime.name.as_str() == "php"
            && crate::version::PatchVersion::parse(runtime.version.as_str())
                .is_some_and(|parsed| parsed.line() == line)
    })
}

/// The newest installed PHP line, the friendly default a site is added on.
pub fn newest_installed_line(paths: &Paths) -> Option<String> {
    let installed = crate::install::installed(paths).ok()?;
    let mut newest: Option<(crate::version::PatchVersion, String)> = None;
    for runtime in installed {
        if runtime.name.as_str() != "php" {
            continue;
        }
        if let Some(parsed) = crate::version::PatchVersion::parse(runtime.version.as_str()) {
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
            rewrite: Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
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

    /// A store that never had a Node choice is written back byte for byte
    /// (so app versions before the field still read it); a chosen major
    /// is stored and cleared again, and one that is not a major is refused
    /// on save and on load.
    #[test]
    fn a_node_choice_is_stored_only_while_set() {
        let (_dir, paths) = profile();
        save(&paths, &[site(&paths, "myapp", "8.5")]).unwrap();
        let before = fs::read(store_path(&paths)).unwrap();
        assert!(!String::from_utf8_lossy(&before).contains("node"));
        save(&paths, &load(&paths).unwrap()).unwrap();
        assert_eq!(fs::read(store_path(&paths)).unwrap(), before);

        let changed = set_node(&paths, "myapp", Some("16")).unwrap();
        assert_eq!(changed.node.as_deref(), Some("16"));
        assert_eq!(load(&paths).unwrap()[0].node.as_deref(), Some("16"));
        assert!(
            String::from_utf8_lossy(&fs::read(store_path(&paths)).unwrap())
                .contains("\"node\": \"16\"")
        );
        set_node(&paths, "myapp", None).unwrap();
        assert_eq!(fs::read(store_path(&paths)).unwrap(), before);

        for bad in ["", "022", "v22", "22.1", "1234", "lts/jod"] {
            let err = set_node(&paths, "myapp", Some(bad)).unwrap_err();
            assert!(err.to_string().contains("is not a major"), "{bad}: {err}");
        }
        let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
        entry["node"] = serde_json::Value::String("x".to_owned());
        write_raw(&paths, serde_json::to_string(&[entry]).unwrap().as_bytes());
        let err = load(&paths).unwrap_err();
        assert!(matches!(err, Error::SiteStoreInvalid { .. }), "{err:?}");
    }

    /// A store that never had a start-up command is written back byte
    /// for byte; a command is stored and cleared again; one that breaks a
    /// shape rule is refused on save and on load; a port of CK Dev's own
    /// or of another site's command, and a service id another site's
    /// command has, are refused when the command is set.
    #[test]
    fn a_startup_command_is_stored_only_while_set_and_checked_when_set() {
        let (_dir, paths) = profile();
        let tunnel = |port| Startup {
            script: "exec ssh -N tunnel\n".to_owned(),
            port,
        };
        save(&paths, &[site(&paths, "myapp", "8.5")]).unwrap();
        let before = fs::read(store_path(&paths)).unwrap();
        assert!(!String::from_utf8_lossy(&before).contains("startup"));
        save(&paths, &load(&paths).unwrap()).unwrap();
        assert_eq!(fs::read(store_path(&paths)).unwrap(), before);

        if cfg!(windows) {
            let err = set_startup(&paths, "myapp", Some(tunnel(None))).unwrap_err();
            assert!(
                err.to_string().contains("not supported on Windows"),
                "{err}"
            );
            return;
        }
        let changed = set_startup(&paths, "myapp", Some(tunnel(Some(25432)))).unwrap();
        assert_eq!(changed.startup, Some(tunnel(Some(25432))));
        assert_eq!(load(&paths).unwrap()[0].startup, Some(tunnel(Some(25432))));
        set_startup(&paths, "myapp", None).unwrap();
        assert_eq!(fs::read(store_path(&paths)).unwrap(), before);

        let refused = |slug: &str, startup: Startup| {
            set_startup(&paths, slug, Some(startup))
                .unwrap_err()
                .to_string()
        };
        let empty = Startup {
            script: "  ".to_owned(),
            port: None,
        };
        assert!(refused("myapp", empty).contains("is empty"));
        for port in [ports::WEB, ports::MYSQL, ports::php_fpm("7.4").unwrap()] {
            assert!(
                refused("myapp", tunnel(Some(port))).contains("CK Dev's own ports"),
                "{port}"
            );
        }
        assert!(refused("nosuch", tunnel(None)).contains("not in the site list"));

        // Another site's command keeps its port and its id.
        let mut sites = load(&paths).unwrap();
        for slug in ["a-very-long-site-name-16053", "a-very-long-site-name-32373"] {
            sites.push(site(&paths, slug, "8.5"));
        }
        save(&paths, &sites).unwrap();
        set_startup(&paths, "myapp", Some(tunnel(Some(25432)))).unwrap();
        let err = refused("a-very-long-site-name-16053", tunnel(Some(25432)));
        assert!(err.contains("already myapp's start-up port"), "{err}");
        // These two slugs share 18 characters and the hash's 8 hex.
        assert_eq!(
            startup::service_id("a-very-long-site-name-16053").unwrap(),
            startup::service_id("a-very-long-site-name-32373").unwrap()
        );
        set_startup(&paths, "a-very-long-site-name-16053", Some(tunnel(None))).unwrap();
        let err = refused("a-very-long-site-name-32373", tunnel(None));
        assert!(err.contains("same service id"), "{err}");

        // A shape rule holds on load too.
        let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
        entry["startup"] = serde_json::json!({"script": "run", "port": 80});
        write_raw(&paths, serde_json::to_string(&[entry]).unwrap().as_bytes());
        let err = load(&paths).unwrap_err();
        assert!(err.to_string().contains("below 1024"), "{err}");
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

    /// The `front_controller` switch reads as the preset it became, and
    /// the next write holds `rewrite` alone.
    #[test]
    fn an_old_front_controller_switch_reads_as_its_rewrite() {
        let (_dir, paths) = profile();
        let entry = |front_controller: Option<bool>| {
            let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
            let fields = entry.as_object_mut().unwrap();
            fields.remove("rewrite").unwrap();
            if let Some(on) = front_controller {
                fields.insert("front_controller".to_owned(), on.into());
            }
            entry
        };
        for (stored, rewrite) in [
            (Some(true), Rewrite::FrontController),
            (Some(false), Rewrite::CleanUrls),
            (None, Rewrite::CleanUrls),
        ] {
            let bytes = serde_json::to_vec(&[entry(stored)]).unwrap();
            write_raw(&paths, &bytes);
            assert_eq!(load(&paths).unwrap()[0].rewrite, rewrite, "{stored:?}");
        }

        save(&paths, &load(&paths).unwrap()).unwrap();
        let text = fs::read_to_string(store_path(&paths)).unwrap();
        assert!(!text.contains("front_controller"), "{text}");
        assert!(text.contains(r#""preset": "clean_urls""#), "{text}");

        let mut both = entry(Some(true));
        both["rewrite"] = serde_json::json!({"preset": "none"});
        write_raw(&paths, &serde_json::to_vec(&[both]).unwrap());
        let err = load(&paths).unwrap_err();
        assert!(matches!(err, Error::SiteStoreInvalid { .. }), "{err:?}");
    }

    #[test]
    fn a_rewrite_round_trips_and_custom_rules_are_checked_on_load() {
        let (_dir, paths) = profile();
        save(&paths, &[site(&paths, "myapp", "8.5")]).unwrap();
        for rewrite in [
            Rewrite::None,
            Rewrite::Custom {
                rules: "location = /ping {\n\treturn 204;\n}\n".to_owned(),
            },
        ] {
            set_rewrite(&paths, "myapp", rewrite.clone()).unwrap();
            assert_eq!(load(&paths).unwrap()[0].rewrite, rewrite);
        }

        // A preset holds no rules of its own.
        let mut entry = serde_json::to_value(site(&paths, "myapp", "8.5")).unwrap();
        for preset in ["clean_urls", "front_controller", "none"] {
            entry["rewrite"] = serde_json::json!({"preset": preset, "rules": "return 404;"});
            write_raw(&paths, &serde_json::to_vec(&[entry.clone()]).unwrap());
            let err = load(&paths).unwrap_err();
            assert!(
                matches!(err, Error::SiteStoreInvalid { .. }),
                "{preset}: {err:?}"
            );
        }
        entry["rewrite"] = serde_json::json!({"preset": "custom", "rules": "root /etc;"});
        write_raw(&paths, &serde_json::to_vec(&[entry]).unwrap());
        let err = load(&paths).unwrap_err();
        assert!(
            matches!(&err, Error::SiteStoreInvalid { reason, .. } if reason.contains("'root'")),
            "{err:?}"
        );
    }

    /// A store written before `web_dir` and `https` existed loads, serves
    /// the site directory itself and keeps HTTPS on.
    #[test]
    fn an_old_store_loads_with_the_folder_itself_and_https_on() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("myapp");
        let old = format!(
            r#"[{{"slug":"myapp","root":{},"php_line":"8.5","front_controller":true}}]"#,
            serde_json::to_string(&root).unwrap()
        );
        write_raw(&paths, old.as_bytes());

        let sites = load(&paths).unwrap();

        assert_eq!(sites[0].rewrite, Rewrite::FrontController);
        assert_eq!(sites[0].web_dir, "");
        assert!(sites[0].https);
        assert_eq!(sites[0].web_root().to_str(), root.to_str());
        let public = Site {
            web_dir: "public".to_owned(),
            ..sites[0].clone()
        };
        assert_eq!(public.web_root(), root.join("public"));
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

    /// Every running-directory shape that could leave the site directory,
    /// or mean something else on another OS, is refused before any disk
    /// read; the elevated hosts helper relies on the same check.
    #[test]
    fn running_directories_that_break_a_rule_are_refused() {
        let (_dir, paths) = profile();
        for bad in [
            "/public",
            "public/",
            "public//app",
            "..",
            "../elsewhere",
            "public/..",
            ".",
            "./public",
            "public/./app",
            "public\\app",
            "pub\nlic",
            "pub\u{7}lic",
        ] {
            let entry = Site {
                web_dir: bad.to_owned(),
                ..site(&paths, "myapp", "8.5")
            };
            let err = entry.validate_shape().unwrap_err();
            assert!(
                matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("running directory")),
                "{bad:?}: {err:?}"
            );
        }
        for good in ["", "public", "web/app", "a..b"] {
            let entry = Site {
                web_dir: good.to_owned(),
                ..site(&paths, "myapp", "8.5")
            };
            entry.validate_shape().unwrap();
        }
    }

    /// A running directory that is a link out of the site directory is
    /// refused when it is added or chosen. Once in the store it never
    /// locks the store: it loads, is not served, and it and every other
    /// site can still be changed or removed.
    #[cfg(unix)]
    #[test]
    fn a_running_directory_linked_outside_the_site_directory_is_refused() {
        let (dir, paths) = profile();
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let root = paths.home.join("projects").join("myapp");
        std::os::unix::fs::symlink(&elsewhere, root.join("public")).unwrap();
        let entry = Site {
            web_dir: "public".to_owned(),
            ..site(&paths, "myapp", "8.5")
        };

        let err = entry.validate(&paths).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("outside the site directory")),
            "{err:?}"
        );
        let other = site(&paths, "other", "8.5");
        write_raw(
            &paths,
            serde_json::to_string(&[entry.clone(), other])
                .unwrap()
                .as_bytes(),
        );
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded[0], entry);
        assert_eq!(
            loaded[0].folder_problem_kind(&paths),
            Some(FolderProblem::LinksOutside)
        );
        assert!(loaded[1].folders_ready(&paths));
        assert_eq!(loaded[1].folder_problem_kind(&paths), None);
        set_line(&paths, "other", "8.4").unwrap();
        set_https(&paths, "myapp", false).unwrap();
        remove(&paths, "myapp").unwrap();
        assert_eq!(load(&paths).unwrap().len(), 1);

        // A link that stays inside the site directory is fine.
        fs::create_dir_all(root.join("dist")).unwrap();
        std::os::unix::fs::symlink(root.join("dist"), root.join("served")).unwrap();
        Site {
            web_dir: "served".to_owned(),
            ..site(&paths, "myapp", "8.5")
        }
        .validate(&paths)
        .unwrap();
    }

    /// A stored site whose folder ended up inside CK Dev's data folder is
    /// not served, and never locks the store.
    #[test]
    fn a_stored_site_inside_the_data_folder_is_not_served_and_can_be_removed() {
        let (_dir, paths) = profile();
        let inside = paths.data.join("planted");
        fs::create_dir_all(&inside).unwrap();
        let sneaky = Site {
            root: inside,
            ..site(&paths, "sneaky", "8.5")
        };
        assert!(matches!(
            sneaky.validate(&paths).unwrap_err(),
            Error::InvalidSite { .. }
        ));
        write_raw(
            &paths,
            serde_json::to_string(&[sneaky, site(&paths, "myapp", "8.5")])
                .unwrap()
                .as_bytes(),
        );

        let loaded = load(&paths).unwrap();
        assert_eq!(
            loaded[0].folder_problem_kind(&paths),
            Some(FolderProblem::InsideData)
        );
        assert!(loaded[1].folders_ready(&paths));
        set_https(&paths, "myapp", false).unwrap();
        remove(&paths, "sneaky").unwrap();
        assert_eq!(load(&paths).unwrap().len(), 1);

        // A site directory around the data folder breaks the same rule.
        let around = Site {
            root: paths.data.parent().unwrap().to_path_buf(),
            ..site(&paths, "around", "8.5")
        };
        assert_eq!(
            around.folder_problem_kind(&paths),
            Some(FolderProblem::InsideData)
        );
    }

    /// Nginx has no escape for `$` in a path it may expand, so a folder
    /// whose path holds one is refused when added or chosen, never
    /// suggested, and a stored one is not served.
    #[test]
    fn a_folder_path_with_a_dollar_is_refused_and_never_served() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("myapp");
        fs::create_dir_all(root.join("pub$lic")).unwrap();
        let dollar_dir = Site {
            web_dir: "pub$lic".to_owned(),
            ..site(&paths, "dollar", "8.5")
        };
        let err = add(&paths, dollar_dir.clone()).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains('$')),
            "{err:?}"
        );
        let dollar_root = paths.home.join("projects").join("my$app");
        fs::create_dir_all(&dollar_root).unwrap();
        let err = add(
            &paths,
            Site {
                root: dollar_root.clone(),
                ..site(&paths, "rooted", "8.5")
            },
        )
        .unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains('$')),
            "{err:?}"
        );
        add(&paths, site(&paths, "myapp", "8.5")).unwrap();
        let err = set_dirs(&paths, "myapp", dollar_root, None).unwrap_err();
        assert!(matches!(err, Error::InvalidSite { .. }), "{err:?}");

        // Already in the store: it loads and is not served.
        write_raw(
            &paths,
            serde_json::to_string(&[dollar_dir]).unwrap().as_bytes(),
        );
        let loaded = load(&paths).unwrap();
        assert_eq!(
            loaded[0].folder_problem_kind(&paths),
            Some(FolderProblem::Dollar)
        );

        assert!(detect(&root).unwrap().subfolders.is_empty());
    }

    /// A site whose folder went missing still loads and can still be
    /// changed or removed (it answers 503 until the folder is back), but a
    /// site cannot be added, or pointed, at a folder that does not exist.
    #[test]
    fn a_missing_folder_loads_but_is_refused_when_added_or_chosen() {
        let (_dir, paths) = profile();
        let gone = Site {
            root: paths.home.join("projects").join("moved-away"),
            ..site(&paths, "gone", "8.5")
        };
        write_raw(
            &paths,
            serde_json::to_string(std::slice::from_ref(&gone))
                .unwrap()
                .as_bytes(),
        );

        let loaded = load(&paths).unwrap();
        assert_eq!(loaded, [gone]);
        assert_eq!(
            loaded[0].folder_problem_kind(&paths),
            Some(FolderProblem::Missing)
        );
        set_https(&paths, "gone", false).unwrap();

        let err = add(
            &paths,
            Site {
                root: paths.home.join("projects").join("absent"),
                ..site(&paths, "other", "8.5")
            },
        )
        .unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("does not exist")),
            "{err:?}"
        );
        let err = set_dirs(
            &paths,
            "gone",
            paths.home.join("projects").join("myapp"),
            Some("public".to_owned()),
        )
        .unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("running directory does not exist")),
            "{err:?}"
        );

        // Pointing it back at a real folder heals it.
        let healed = set_dirs(
            &paths,
            "gone",
            paths.home.join("projects").join("myapp"),
            Some(String::new()),
        )
        .unwrap();
        assert!(healed.folders_ready(&paths));
        assert!(!healed.https, "the other fields are kept");

        // No running directory given keeps the stored one.
        let myapp = paths.home.join("projects").join("myapp");
        fs::create_dir_all(myapp.join("public")).unwrap();
        set_dirs(&paths, "gone", myapp.clone(), Some("public".to_owned())).unwrap();
        let kept = set_dirs(&paths, "gone", myapp, None).unwrap();
        assert_eq!(kept.web_dir, "public");
        remove(&paths, "gone").unwrap();
        assert!(load(&paths).unwrap().is_empty());
    }

    #[test]
    fn detect_suggests_public_and_the_fallback_for_a_laravel_tree() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("myapp");
        for folder in ["app", "public", "vendor", ".git", "web"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("public").join("index.php"), "<?php").unwrap();
        // `web` is a candidate too, but it holds no index.php.
        fs::write(root.join("artisan"), "#!/usr/bin/env php").unwrap();
        fs::write(root.join("composer.json"), "{}").unwrap();
        fs::write(root.join("README.md"), "").unwrap();

        let found = detect(&root).unwrap();

        assert_eq!(found.subfolders, ["app", "public", "vendor", "web"]);
        assert_eq!(found.web_dir.as_deref(), Some("public"));
        assert_eq!(found.rewrite, "front_controller");
    }

    #[test]
    fn detect_suggests_nothing_for_an_empty_folder() {
        let (_dir, paths) = profile();
        let found = detect(&paths.home.join("projects").join("myapp")).unwrap();
        assert_eq!(
            found,
            Detect {
                subfolders: Vec::new(),
                web_dir: None,
                rewrite: "clean_urls",
            }
        );
    }

    /// The starter page lands in the running directory, which the scaffold
    /// creates inside the site directory.
    #[test]
    fn a_scaffold_writes_the_page_into_the_running_directory() {
        let (_dir, paths) = profile();
        let root = paths.home.join("projects").join("fresh");
        let entry = Site {
            root: root.clone(),
            web_dir: "public".to_owned(),
            ..site(&paths, "fresh", "8.5")
        };

        let added = scaffold(&paths, entry).unwrap();

        assert!(root.join("public").join("index.php").is_file());
        assert!(!root.join("index.php").exists());
        assert_eq!(added.web_dir, "public");
    }
}
