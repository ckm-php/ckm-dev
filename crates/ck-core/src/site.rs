//! The user's sites: a site directory, the running directory served and a PHP line each (D11, D35),
//! in `state/sites.json`. A corrupt store refuses the start rather than drop a site; a stored site
//! with a bad folder answers 503 while the others keep serving.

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

/// One site: folder, served directory, PHP line, rewrite and HTTPS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredSite")]
pub struct Site {
    /// The site answers at `<slug>.test`.
    pub slug: String,
    /// The folder the user chose. Never served from, inside or around CK Dev's data folder, which
    /// holds private files.
    pub root: PathBuf,
    /// The PHP minor line (D11). An uninstalled line answers 503.
    pub php_line: String,
    /// URL rewrite rules (D51).
    pub rewrite: Rewrite,
    /// The served folder inside `root`, `/`-separated; empty serves `root`.
    pub web_dir: String,
    pub https: bool,
    /// The Node major for terminal commands, if chosen. Left out while unset, so older app versions
    /// still read the store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The start-up command; left out while unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<Startup>,
}

/// Older store forms: `front_controller` became `rewrite`.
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

/// Stores from before `https` served every site over HTTPS.
const fn https_default() -> bool {
    true
}

/// What [`detect`] finds in a project folder, to prefill the Add-site form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Detect {
    pub subfolders: Vec<String>,
    pub web_dir: Option<String>,
    pub rewrite: &'static str,
}

impl Site {
    /// The domain the site answers on: `<slug>.test`.
    pub fn domain(&self) -> String {
        format!("{}.test", self.slug)
    }

    /// `root` plus `web_dir`; a plain `join("")` would add a trailing separator.
    pub fn web_root(&self) -> PathBuf {
        let mut path = self.root.clone();
        if !self.web_dir.is_empty() {
            for part in self.web_dir.split('/') {
                path.push(part);
            }
        }
        path
    }

    /// Shape rules only, no disk reads: what renderers and the hosts helper rely on.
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

    /// Every rule, with both folders existing; for adding or changing a site. Best effort against
    /// accidents, not a security boundary against link swapping.
    pub fn validate(&self, paths: &Paths) -> Result<()> {
        self.validate_servable()?;
        match self.folder_problem(paths) {
            None => Ok(()),
            Some(reason) => Err(invalid(&self.slug, reason)),
        }
    }

    /// Shape plus the `$` rule, before CK Dev creates folders.
    fn validate_servable(&self) -> Result<()> {
        self.validate_shape()?;
        match self.dollar_problem() {
            None => Ok(()),
            Some(reason) => Err(invalid(&self.slug, reason)),
        }
    }

    /// Both folders exist and pass the rules; otherwise 503.
    pub fn folders_ready(&self, paths: &Paths) -> bool {
        self.folder_check(paths).is_none()
    }

    /// Why the site is not served, `None` when it is.
    pub fn folder_problem(&self, paths: &Paths) -> Option<&'static str> {
        self.folder_check(paths).map(|(_, reason)| reason)
    }

    /// The rule broken, for the window.
    pub fn folder_problem_kind(&self, paths: &Paths) -> Option<FolderProblem> {
        self.folder_check(paths).map(|(kind, _)| kind)
    }

    /// The data-folder check uses the configured path even when missing.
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

    /// Nginx reads `$` in `root` as a variable and cannot escape it.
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

/// Why a stored site is not served (D35).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderProblem {
    Missing,
    LinksOutside,
    InsideData,
    Dollar,
}

const DATA_FOLDER: &str = "the site's folder is CK Dev's own data folder, at it, inside it or \
                           around it; a site is served from a project folder outside it";

/// Never the data folder, inside it or around it, compared both canonicalized and as configured.
fn outside_data(folder: &Path, paths: &Paths) -> bool {
    let canonical = fs::canonicalize(&paths.data).unwrap_or_else(|_| paths.data.clone());
    [&canonical, &paths.data]
        .iter()
        .all(|data| !folder.starts_with(data) && !data.starts_with(folder))
}

/// Empty, or relative `/`-separated names: nothing that could leave the site directory or mean
/// something else on another OS.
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

/// Parses and checks shapes without disk reads, for the elevated hosts helper.
pub fn parse(bytes: &[u8], path: &Path) -> Result<Vec<Site>> {
    let sites: Vec<Site> = serde_json::from_slice(bytes).map_err(|e| {
        // The parse error may quote file bytes, so it is escaped.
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

/// Names the store file, so a hand edit is easy to find.
fn store_error(path: &Path) -> impl Fn(Error) -> Error + '_ {
    move |e| match e {
        Error::InvalidSite { slug, reason } => {
            store_invalid(path, format!("site {slug} is not valid: {reason}"))
        }
        other => other,
    }
}

/// The sites in store order; none when missing. Broken folders still load (503).
pub fn load(paths: &Paths) -> Result<Vec<Site>> {
    let path = store_path(paths);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read", &path, e)),
    };
    parse(&bytes, &path)
}

/// Validates and writes atomically. Folders are not checked, so a broken site can still be changed
/// or removed.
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
    // The commands embed the sites' lines; a failed rewrite is repaired at the next start.
    let _ = crate::launchers::refresh(paths);
    Ok(())
}

/// Adds a site; takes effect at the next supervisor start.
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

/// Adds a site whose folders CK Dev creates, with a starter `index.php`. Never overwrites, never
/// writes into the data folder or through an outward link, and rolls back on failure.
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
    // Resolve before creating: nothing is made inside the data folder.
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
    // Only folders this call made are removed, and only if empty.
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
            // Nothing is created beneath a link leading outside the site directory.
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
            // No site was stored, so the page goes too.
            let _ = fs::remove_file(&index);
            take_back(&created);
            Err(e)
        }
    }
}

/// `remove_dir` removes only empty folders.
fn take_back(created: &[PathBuf]) {
    for folder in created.iter().rev() {
        let _ = fs::remove_dir(folder);
    }
}

fn overwrite_refused(slug: &str) -> Error {
    invalid(
        slug,
        "the running directory already holds an index.php; CK Dev never overwrites one — \
         add the site as it is, or choose another folder",
    )
}

/// The folder name is read by PHP at request time, never spliced into the source, where it could
/// run as code.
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

/// `save` checks the whole list again.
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

/// The major need not be installed yet.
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

/// Sets or clears the start-up command. A new one may not take a CK Dev or other site's port or
/// service id; checked only here, so old stores still load. Windows is refused.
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

/// The shape the `node` launcher reads.
fn is_node_major(text: &str) -> bool {
    (1..=3).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && !text.starts_with('0')
}

/// `None` keeps the running directory.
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

/// Off never removes the CA (D35).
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

/// Served at the next start; [`apply_site_rewrite`] also updates the running Nginx.
pub fn set_rewrite(paths: &Paths, slug: &str, rewrite: Rewrite) -> Result<Site> {
    let (sites, changed) = rewritten(paths, slug, rewrite)?;
    save(paths, &sites)?;
    Ok(changed)
}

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

/// The first with an `index.php` wins (D35).
const WEB_DIR_CANDIDATES: [&str; 6] = ["public", "web", "www", "htdocs", "public_html", "webroot"];
/// So a huge folder cannot stall the form.
const DETECT_SCAN_LIMIT: usize = 4096;
const DETECT_LIST_LIMIT: usize = 200;

/// Suggests the running directory and rewrite for a picked folder, read-only and without following
/// links. Front controller only for Composer, Laravel or Symfony projects, since it would hide a
/// plain site's 404s.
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
        // `file_type` does not follow links.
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

    // Links are never followed.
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

/// Removes a site and returns it, so its start-up command can be stopped. Its certificate stays.
pub fn remove(paths: &Paths, slug: &str) -> Result<Site> {
    let mut sites = load(paths)?;
    let Some(index) = sites.iter().position(|site| site.slug == slug) else {
        return Err(invalid(slug, "is not in the site list"));
    };
    let removed = sites.remove(index);
    save(paths, &sites)?;
    Ok(removed)
}

/// For the "needs PHP 8.x" badge.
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

/// The default line for a new site.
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
        // A hand-edited store holds any bytes, and the message reaches a terminal.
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

    /// The data folder is created through the code so the Windows DACL check passes.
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

    /// Bypasses `save`'s validation, like a hand edit.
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

        // A root around the data folder would serve it.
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
        // PHP names the folder at request time.
        assert!(page.contains("htmlspecialchars(__DIR__)"));
        assert!(!page.contains(&root.display().to_string()));
        assert_eq!(load(&paths).unwrap(), [added]);
    }

    /// The store's folder is a link, which `save` refuses only after the page was written.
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
        fs::create_dir_all(paths.runtimes_dir().join("php").join("8.5.13-ck1")).unwrap();

        assert!(add(&paths, site(&paths, "myapp", "8.5")).unwrap().slug == "myapp");
        assert_eq!(load(&paths).unwrap().len(), 1);
        assert!(line_installed(&paths, "8.5"));
        assert!(!line_installed(&paths, "8.4"));
        assert_eq!(newest_installed_line(&paths).as_deref(), Some("8.5"));

        let err = add(&paths, site(&paths, "myapp", "8.4")).unwrap_err();
        assert!(
            matches!(&err, Error::InvalidSite { reason, .. } if reason.contains("already exists")),
            "{err:?}"
        );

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

        fs::create_dir_all(root.join("dist")).unwrap();
        std::os::unix::fs::symlink(root.join("dist"), root.join("served")).unwrap();
        Site {
            web_dir: "served".to_owned(),
            ..site(&paths, "myapp", "8.5")
        }
        .validate(&paths)
        .unwrap();
    }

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

        let healed = set_dirs(
            &paths,
            "gone",
            paths.home.join("projects").join("myapp"),
            Some(String::new()),
        )
        .unwrap();
        assert!(healed.folders_ready(&paths));
        assert!(!healed.https, "the other fields are kept");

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
