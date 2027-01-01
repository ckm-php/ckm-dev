//! The PHP settings per line (`state/php-settings.json`). Only what the user set is stored and
//! rendered; unknown fields and bad values are refused; cross-field rules use effective values.
//! Directives are free `key = value` lines that may not load extensions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, escape_untrusted};
use crate::paths::Paths;
use crate::service_settings::{Invalid, check_range, invalid_store, read_store, write_store};
use crate::{config, install, php_manifest, ports};

/// The largest additional-directives text, in bytes.
pub const MAX_DIRECTIVES_BYTES: usize = 8 * 1024;

const MAX_KEY: usize = 64;

const MAX_TIMEZONE: usize = 64;

/// PHP's built-in sizes, used when only one side is set.
const PHP_UPLOAD_MAX_MB: u32 = 2;
const PHP_POST_MAX_MB: u32 = 8;

/// The generated pool's values.
const FPM_MAX_CHILDREN: u32 = 5;
const FPM_START_SERVERS: u32 = 2;
const FPM_MIN_SPARE: u32 = 1;
const FPM_MAX_SPARE: u32 = 3;

/// One PHP line's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhpSettings {
    #[serde(skip_serializing_if = "PhpIni::is_empty")]
    pub ini: PhpIni,
    #[serde(skip_serializing_if = "FpmPool::is_empty")]
    pub fpm: FpmPool,
    #[serde(skip_serializing_if = "ExtensionChoices::is_empty")]
    pub extensions: ExtensionChoices,
    /// Additional `key = value` lines for the ini ([`check_directives`]).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub directives: String,
}

impl PhpSettings {
    pub fn is_empty(&self) -> bool {
        self.ini.is_empty()
            && self.fpm.is_empty()
            && self.extensions.is_empty()
            && self.directives.is_empty()
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        self.ini.validate()?;
        self.fpm.validate()?;
        self.extensions.validate()?;
        check_directives(&self.directives)
    }
}

/// The php.ini form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhpIni {
    /// -1 (no limit) or 16–65536 MB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<i32>,
    /// 1–65536 MB, at most the effective `post_max_size_mb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_max_filesize_mb: Option<u32>,
    /// 1–65536 MB, at least the effective `upload_max_filesize_mb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_max_size_mb: Option<u32>,
    /// 0–86400 s (0: no limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_execution_time: Option<u32>,
    /// 0–86400 s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_time: Option<u32>,
    /// 1–1000000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_vars: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_errors: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_open_tag: Option<bool>,
    /// `opcache.enable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opcache_enable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_reporting: Option<ErrorReporting>,
    /// `date.timezone`: an IANA name such as `Asia/Yangon` ([`check_timezone`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_timezone: Option<String>,
}

impl PhpIni {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What an unset field means. `max_input_time` is left out: PHP's -1 means `max_execution_time`
    /// applies.
    pub fn defaults() -> Self {
        Self {
            memory_limit_mb: Some(128),
            upload_max_filesize_mb: Some(PHP_UPLOAD_MAX_MB),
            post_max_size_mb: Some(PHP_POST_MAX_MB),
            max_execution_time: Some(30),
            max_input_time: None,
            max_input_vars: Some(1_000),
            display_errors: Some(true),
            short_open_tag: Some(true),
            opcache_enable: Some(true),
            error_reporting: Some(ErrorReporting::All),
            date_timezone: Some("UTC".to_owned()),
        }
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        if let Some(limit) = self.memory_limit_mb
            && limit != -1
            && !(16..=65_536).contains(&limit)
        {
            return Err(Invalid::new(
                "memory_limit_mb",
                format!("{limit} is neither -1 (no limit) nor within 16–65536 MB"),
            ));
        }
        check_range(
            "upload_max_filesize_mb",
            self.upload_max_filesize_mb,
            1,
            65_536,
            "MB",
        )?;
        check_range("post_max_size_mb", self.post_max_size_mb, 1, 65_536, "MB")?;
        let upload = self.upload_max_filesize_mb.unwrap_or(PHP_UPLOAD_MAX_MB);
        let post = self.post_max_size_mb.unwrap_or(PHP_POST_MAX_MB);
        if post < upload {
            return Err(Invalid::new(
                "post_max_size_mb",
                format!("{post} MB is below upload_max_filesize_mb ({upload} MB)"),
            ));
        }
        check_range(
            "max_execution_time",
            self.max_execution_time,
            0,
            86_400,
            "s",
        )?;
        check_range("max_input_time", self.max_input_time, 0, 86_400, "s")?;
        check_range("max_input_vars", self.max_input_vars, 1, 1_000_000, "vars")?;
        if let Some(zone) = &self.date_timezone {
            check_timezone(zone)?;
        }
        Ok(())
    }
}

/// The `error_reporting` choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorReporting {
    All,
    NoDeprecated,
    /// `E_ERROR | E_PARSE | E_CORE_ERROR | E_COMPILE_ERROR | E_USER_ERROR | E_RECOVERABLE_ERROR`
    ErrorsOnly,
}

/// The FPM pool form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FpmPool {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pm: Option<PmMode>,
    /// 1–1024.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_children: Option<u32>,
    /// 1–1024; for `dynamic`, within the spare range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_servers: Option<u32>,
    /// 1–1024; for `dynamic`, at most `max_spare_servers`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_spare_servers: Option<u32>,
    /// 1–1024; for `dynamic`, at most `max_children`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_spare_servers: Option<u32>,
    /// 0–86400 s (0: no limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_terminate_timeout: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EffectivePool {
    pub(crate) pm: PmMode,
    pub(crate) max_children: u32,
    pub(crate) start_servers: u32,
    pub(crate) min_spare_servers: u32,
    pub(crate) max_spare_servers: u32,
}

/// How FPM manages its workers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PmMode {
    Static,
    Dynamic,
    Ondemand,
}

impl PmMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Dynamic => "dynamic",
            Self::Ondemand => "ondemand",
        }
    }
}

impl FpmPool {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The generated pool's values, which an unset field keeps.
    pub fn defaults() -> Self {
        Self {
            pm: Some(PmMode::Dynamic),
            max_children: Some(FPM_MAX_CHILDREN),
            start_servers: Some(FPM_START_SERVERS),
            min_spare_servers: Some(FPM_MIN_SPARE),
            max_spare_servers: Some(FPM_MAX_SPARE),
            request_terminate_timeout: Some(0),
        }
    }

    pub(crate) fn effective(&self) -> EffectivePool {
        EffectivePool {
            pm: self.pm.unwrap_or(PmMode::Dynamic),
            max_children: self.max_children.unwrap_or(FPM_MAX_CHILDREN),
            start_servers: self.start_servers.unwrap_or(FPM_START_SERVERS),
            min_spare_servers: self.min_spare_servers.unwrap_or(FPM_MIN_SPARE),
            max_spare_servers: self.max_spare_servers.unwrap_or(FPM_MAX_SPARE),
        }
    }

    /// Ranges, then FPM's ordering for `dynamic`: `min_spare <= start <= max_spare <=
    /// max_children`.
    pub fn validate(&self) -> Result<(), Invalid> {
        check_range("max_children", self.max_children, 1, 1_024, "workers")?;
        check_range("start_servers", self.start_servers, 1, 1_024, "workers")?;
        check_range(
            "min_spare_servers",
            self.min_spare_servers,
            1,
            1_024,
            "workers",
        )?;
        check_range(
            "max_spare_servers",
            self.max_spare_servers,
            1,
            1_024,
            "workers",
        )?;
        check_range(
            "request_terminate_timeout",
            self.request_terminate_timeout,
            0,
            86_400,
            "s",
        )?;
        let pool = self.effective();
        if pool.pm != PmMode::Dynamic {
            return Ok(());
        }
        let (children, start, min, max) = (
            pool.max_children,
            pool.start_servers,
            pool.min_spare_servers,
            pool.max_spare_servers,
        );
        if max > children {
            return Err(Invalid::new(
                "max_spare_servers",
                format!("{max} is above max_children ({children})"),
            ));
        }
        if min > max {
            return Err(Invalid::new(
                "min_spare_servers",
                format!("{min} is above max_spare_servers ({max})"),
            ));
        }
        if start < min || start > max {
            return Err(Invalid::new(
                "start_servers",
                format!("{start} is outside the spare servers' range ({min}–{max})"),
            ));
        }
        Ok(())
    }
}

/// Loads (default ∪ enable) − disable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionChoices {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub enable: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub disable: BTreeSet<String>,
}

impl ExtensionChoices {
    pub fn is_empty(&self) -> bool {
        self.enable.is_empty() && self.disable.is_empty()
    }

    /// Names are `[a-z0-9_]{1,32}`, in one set only; the manifest check happens at render.
    pub fn validate(&self) -> Result<(), Invalid> {
        for (field, names) in [("enable", &self.enable), ("disable", &self.disable)] {
            if let Some(name) = names
                .iter()
                .find(|name| !php_manifest::is_extension_name(name))
            {
                return Err(Invalid::new(
                    field,
                    format!("\"{}\" is not an extension name", escape_untrusted(name)),
                ));
            }
        }
        if let Some(name) = self.enable.intersection(&self.disable).next() {
            return Err(Invalid::new(
                "disable",
                format!("{name} is both enabled and disabled"),
            ));
        }
        Ok(())
    }
}

/// Safe to write unquoted; whether PHP knows the zone is PHP's to say.
pub fn check_timezone(zone: &str) -> Result<(), Invalid> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '/');
    let well_formed = (1..=MAX_TIMEZONE).contains(&zone.len())
        && zone.starts_with(|c: char| c.is_ascii_alphabetic())
        && zone.chars().all(allowed)
        && zone.split('/').all(|part| !part.is_empty() && part != "..");
    if well_formed {
        Ok(())
    } else {
        Err(Invalid::new(
            "date_timezone",
            format!(
                "\"{}\" is not a timezone name such as UTC or Asia/Yangon",
                escape_untrusted(zone)
            ),
        ))
    }
}

/// Each line blank or `key = value`, no sections, no `extension`/`zend_extension`. Quotes must
/// close on their line and `$` only inside double quotes, because a quoted value can otherwise
/// swallow the lines rendered after it.
pub fn check_directives(text: &str) -> Result<(), Invalid> {
    const FIELD: &str = "directives";
    if text.len() > MAX_DIRECTIVES_BYTES {
        return Err(Invalid::new(
            FIELD,
            format!(
                "{} bytes is over the {MAX_DIRECTIVES_BYTES}-byte limit",
                text.len()
            ),
        ));
    }
    for (index, raw) in text.split('\n').enumerate() {
        let number = index + 1;
        let refuse = |why: &str| Invalid::new(FIELD, format!("line {number}: {why}"));
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.chars().any(|c| c.is_control() && c != '\t') {
            return Err(refuse("holds a control character"));
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            return Err(refuse("sections are not allowed"));
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(refuse("is not a key = value line"));
        };
        let key = key.trim();
        let key_ok = (1..=MAX_KEY).contains(&key.len())
            && key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'));
        if !key_ok {
            return Err(refuse(
                "the key must be 1–64 of letters, digits, '_' and '.', starting with a letter",
            ));
        }
        if key.eq_ignore_ascii_case("extension") || key.eq_ignore_ascii_case("zend_extension") {
            return Err(refuse(
                "extensions are turned on and off in the Extensions tab",
            ));
        }
        if let Some(why) = value_problem(value) {
            return Err(refuse(why));
        }
    }
    Ok(())
}

/// Why PHP's ini scanner might not end `value` on its line. `\"` and `"` inside `'…'` are refused;
/// `$` outside double quotes can hide a quote; `${` inside them must be `${NAME}`.
fn value_problem(value: &str) -> Option<&'static str> {
    const QUOTE: &str = "a quote is not closed on the same line";
    const DOLLAR: &str = "'$' is allowed only inside double quotes, and '${' only as ${NAME}";
    let mut open: Option<char> = None;
    let mut previous = None;
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' && previous == Some('\\') {
            return Some(QUOTE);
        }
        if c == '$' {
            if open != Some('"') {
                return Some(DOLLAR);
            }
            if chars.next_if_eq(&'{').is_some() {
                let mut name = 0;
                loop {
                    match chars.next() {
                        Some('}') if name > 0 => break,
                        Some(c) if c.is_ascii_alphanumeric() || c == '_' => name += 1,
                        _ => return Some(DOLLAR),
                    }
                }
                previous = Some('}');
                continue;
            }
        }
        open = match (open, c) {
            (None, '"' | '\'') => Some(c),
            (Some('\''), '"') => return Some(QUOTE),
            (Some(quote), c) if c == quote => None,
            (state, _) => state,
        };
        previous = Some(c);
    }
    open.map(|_| QUOTE)
}

/// What an unset field means, per form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhpDefaults {
    pub ini: PhpIni,
    pub fpm: FpmPool,
}

/// Where an extension comes from in the build's manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionClass {
    Builtin,
    Default,
    Optional,
}

/// One extension of the line's build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionInfo {
    pub name: String,
    pub class: ExtensionClass,
    /// Always for a built-in; otherwise the class and the user's choice.
    pub enabled: bool,
}

/// One line's settings form in one read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhpSettingsInfo {
    pub line: String,
    pub settings: PhpSettings,
    pub defaults: PhpDefaults,
    pub extensions: Vec<ExtensionInfo>,
}

/// `<data>/state/php-settings.json`
pub fn store_path(paths: &Paths) -> PathBuf {
    paths.state_dir().join("php-settings.json")
}

/// A PHP line with a fixed FPM port.
pub fn check_line(line: &str) -> Result<()> {
    if ports::php_fpm(line).is_some() {
        Ok(())
    } else {
        Err(Error::Internal(format!(
            "'{}' is not a PHP line CK Dev runs",
            escape_untrusted(line)
        )))
    }
}

/// A missing store is nothing set.
pub fn load(paths: &Paths) -> Result<BTreeMap<String, PhpSettings>> {
    let path = store_path(paths);
    let store: BTreeMap<String, PhpSettings> = read_store(&path)?;
    for (line, settings) in &store {
        if ports::php_fpm(line).is_none() {
            return Err(invalid_store(
                &path,
                format!("'{}' is not a PHP line CK Dev runs", escape_untrusted(line)),
            ));
        }
        settings
            .validate()
            .map_err(|invalid| invalid_store(&path, format!("PHP {line}: {invalid}")))?;
    }
    Ok(store)
}

/// `line`'s stored settings; nothing set when the store has none.
pub fn get(paths: &Paths, line: &str) -> Result<PhpSettings> {
    check_line(line)?;
    Ok(load(paths)?.remove(line).unwrap_or_default())
}

/// `line`'s settings, defaults and extensions (none if the build is missing or unreadable).
pub fn info(paths: &Paths, line: &str) -> Result<PhpSettingsInfo> {
    let settings = get(paths, line)?;
    let extensions = match installed_root(paths, line)? {
        Some(root) => php_manifest::list(&root, &settings.extensions),
        None => Vec::new(),
    };
    Ok(PhpSettingsInfo {
        line: line.to_owned(),
        settings,
        defaults: PhpDefaults {
            ini: PhpIni::defaults(),
            fpm: FpmPool::defaults(),
        },
        extensions,
    })
}

/// Every rule, plus extension names against the installed build; uninstalled lines are checked when
/// rendered.
pub fn check(paths: &Paths, line: &str, settings: &PhpSettings) -> Result<()> {
    check_line(line)?;
    settings.validate()?;
    if let Some(root) = installed_root(paths, line)? {
        php_manifest::check_choices(&root, &settings.extensions)?;
    }
    Ok(())
}

/// Nothing would check or run settings for an uninstalled line.
pub fn require_installed(paths: &Paths, line: &str) -> Result<()> {
    if installed_root(paths, line)?.is_some() {
        return Ok(());
    }
    Err(Error::Internal(format!(
        "PHP {} is not installed; install it before changing its settings",
        escape_untrusted(line)
    )))
}

fn installed_root(paths: &Paths, line: &str) -> Result<Option<PathBuf>> {
    let installed = install::installed(paths)?;
    Ok(config::php_lines(paths, &installed)?
        .into_iter()
        .find(|candidate| candidate.line == line)
        .map(|candidate| candidate.root))
}

/// A line with nothing set leaves the store.
pub fn save(paths: &Paths, line: &str, settings: &PhpSettings) -> Result<()> {
    check(paths, line, settings)?;
    let mut store = load(paths)?;
    if settings.is_empty() {
        store.remove(line);
    } else {
        store.insert(line.to_owned(), settings.clone());
    }
    write_store(paths, &store_path(paths), &store)
}

/// The php.ini keys `ck php set` takes, by PHP's own names.
pub const INI_KEYS: [&str; 11] = [
    "memory_limit",
    "upload_max_filesize",
    "post_max_size",
    "max_execution_time",
    "max_input_time",
    "max_input_vars",
    "display_errors",
    "short_open_tag",
    "opcache.enable",
    "error_reporting",
    "date.timezone",
];

/// Sets one field by PHP's name; `default` clears it. Sizes take `M` or `G`, switches `on`/`off`.
pub fn set_ini(ini: &mut PhpIni, key: &str, value: &str) -> Result<(), Invalid> {
    let clear = value.eq_ignore_ascii_case("default");
    let bad = |what: &str| {
        Invalid::new(
            key,
            format!("\"{}\" is not {what}", escape_untrusted(value)),
        )
    };
    let size = |unlimited: bool| -> Result<Option<i64>, Invalid> {
        if clear {
            return Ok(None);
        }
        if unlimited && value == "-1" {
            return Ok(Some(-1));
        }
        let (digits, factor) = match value.as_bytes().last() {
            Some(b'M' | b'm') => (&value[..value.len() - 1], 1),
            Some(b'G' | b'g') => (&value[..value.len() - 1], 1_024),
            _ => (value, 1),
        };
        digits
            .parse::<u32>()
            .ok()
            .filter(|_| digits.bytes().all(|byte| byte.is_ascii_digit()))
            .map(|number| Some(i64::from(number) * factor))
            .ok_or_else(|| bad("a size such as 256M or 1G"))
    };
    let number = || -> Result<Option<u32>, Invalid> {
        if clear {
            return Ok(None);
        }
        value
            .parse::<u32>()
            .ok()
            .filter(|_| value.bytes().all(|byte| byte.is_ascii_digit()))
            .map(Some)
            .ok_or_else(|| bad("a whole number"))
    };
    let switch = || -> Result<Option<bool>, Invalid> {
        match value.to_ascii_lowercase().as_str() {
            _ if clear => Ok(None),
            "on" => Ok(Some(true)),
            "off" => Ok(Some(false)),
            _ => Err(bad("on or off")),
        }
    };
    // A size past i32 saturates and `validate` refuses it.
    let megabytes = |size: Option<i64>| size.map(|mb| u32::try_from(mb).unwrap_or(u32::MAX));
    match key {
        "memory_limit" => {
            ini.memory_limit_mb = size(true)?.map(|mb| i32::try_from(mb).unwrap_or(i32::MAX));
        }
        "upload_max_filesize" => ini.upload_max_filesize_mb = megabytes(size(false)?),
        "post_max_size" => ini.post_max_size_mb = megabytes(size(false)?),
        "max_execution_time" => ini.max_execution_time = number()?,
        "max_input_time" => ini.max_input_time = number()?,
        "max_input_vars" => ini.max_input_vars = number()?,
        "display_errors" => ini.display_errors = switch()?,
        "short_open_tag" => ini.short_open_tag = switch()?,
        "opcache.enable" => ini.opcache_enable = switch()?,
        "error_reporting" => {
            ini.error_reporting = match value.to_ascii_lowercase().as_str() {
                _ if clear => None,
                "all" => Some(ErrorReporting::All),
                "no_deprecated" => Some(ErrorReporting::NoDeprecated),
                "errors_only" => Some(ErrorReporting::ErrorsOnly),
                _ => return Err(bad("all, no_deprecated or errors_only")),
            };
        }
        "date.timezone" => {
            ini.date_timezone = if clear {
                None
            } else {
                check_timezone(value).map_err(|invalid| Invalid::new(key, invalid.reason))?;
                Some(value.to_owned())
            };
        }
        _ => {
            return Err(Invalid::new(
                "key",
                format!(
                    "\"{}\" is not a setting CK Dev manages; use one of {}",
                    escape_untrusted(key),
                    INI_KEYS.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

/// Default extensions are turned off via `disable`, optional ones on via `enable`; built-in or
/// unknown names are refused.
pub fn choose_extension(
    settings: &mut PhpSettings,
    extensions: &[ExtensionInfo],
    name: &str,
    on: bool,
) -> Result<(), Invalid> {
    let choices = &mut settings.extensions;
    match extensions.iter().find(|info| info.name == name) {
        None => Err(Invalid::new(
            "extension",
            format!(
                "\"{}\" is not an extension of this build",
                escape_untrusted(name)
            ),
        )),
        Some(info) => {
            match info.class {
                ExtensionClass::Builtin => {
                    return Err(Invalid::new(
                        "extension",
                        format!("{name} is built into PHP and always on"),
                    ));
                }
                ExtensionClass::Default if on => choices.disable.remove(name),
                ExtensionClass::Default => choices.disable.insert(name.to_owned()),
                ExtensionClass::Optional if on => choices.enable.insert(name.to_owned()),
                ExtensionClass::Optional => choices.enable.remove(name),
            };
            Ok(())
        }
    }
}

/// What the apply check runs for one installed PHP line ([`php_check`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhpCheckTarget {
    pub ini: PathBuf,
    pub php: PathBuf,
    /// As `php -m` names them; skipped defaults are left out.
    pub extensions: Vec<String>,
}

impl PhpCheckTarget {
    /// [`php_check`] on this target.
    pub fn run(&self) -> Result<()> {
        php_check(&self.ini, &self.php, &self.extensions)
    }
}

/// `None` when the line is not installed.
pub fn check_target(paths: &Paths, line: &str) -> Result<Option<PhpCheckTarget>> {
    check_line(line)?;
    let installed = install::installed(paths)?;
    let Some(php) = config::php_lines_configured(paths, &installed)?
        .into_iter()
        .find(|candidate| candidate.line == line)
    else {
        return Ok(None);
    };
    let extensions = php
        .extensions
        .load
        .iter()
        .map(|load| match load {
            php_manifest::Load::Shared(name) => name.clone(),
            php_manifest::Load::Zend(path) => path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
        .collect();
    Ok(Some(PhpCheckTarget {
        ini: config::php_ini_path(paths, line),
        php: config::php_program(&php.root),
        extensions,
    }))
}

const PHP_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs `php -n -c <ini> -m`: PHP exits 0 on bad values or unloadable extensions, so the output is
/// checked.
pub fn php_check(ini_path: &Path, php_bin: &Path, expected_exts: &[String]) -> Result<()> {
    let mut command = Command::new(php_bin);
    command
        .arg("-n")
        .arg("-c")
        .arg(ini_path)
        .arg("-m")
        .env_clear()
        .stdin(Stdio::null());
    let output = config::run_bounded_within(command, "run php -m", php_bin, PHP_CHECK_TIMEOUT)?;
    check_module_list(
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
        expected_exts,
    )
}

/// Any stderr fails, stdout may only be the module list, and every expected extension must be
/// listed.
fn check_module_list(success: bool, stdout: &str, stderr: &str, expected: &[String]) -> Result<()> {
    let failed = |why: String| Error::Internal(format!("PHP refused the settings: {why}"));
    let quote = |text: &str| {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(4)
            .collect();
        escape_untrusted(&lines.join("; "))
    };
    if !stderr.trim().is_empty() {
        return Err(failed(quote(stderr)));
    }
    if !success {
        return Err(failed("php -m did not exit cleanly".to_owned()));
    }
    let mut modules = BTreeSet::new();
    let mut in_list = false;
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "[PHP Modules]" || line == "[Zend Modules]" {
            in_list = true;
            continue;
        }
        let module_name = line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'));
        if !in_list || !module_name {
            return Err(failed(quote(line)));
        }
        let name = line.to_ascii_lowercase();
        modules.insert(if name == "zend opcache" {
            "opcache".to_owned()
        } else {
            name
        });
    }
    if !in_list {
        return Err(failed("php -m listed no modules".to_owned()));
    }
    let missing: Vec<&str> = expected
        .iter()
        .map(String::as_str)
        .filter(|name| !modules.contains(&name.to_ascii_lowercase()))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(failed(format!(
            "not loaded: {}",
            escape_untrusted(&missing.join(", "))
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::TempDir;

    fn ini(f: fn(&mut PhpIni)) -> PhpSettings {
        let mut settings = PhpSettings::default();
        f(&mut settings.ini);
        settings
    }

    fn fpm(f: fn(&mut FpmPool)) -> PhpSettings {
        let mut settings = PhpSettings::default();
        f(&mut settings.fpm);
        settings
    }

    fn ext(enable: &[&str], disable: &[&str]) -> PhpSettings {
        PhpSettings {
            extensions: ExtensionChoices {
                enable: enable.iter().map(|name| (*name).to_owned()).collect(),
                disable: disable.iter().map(|name| (*name).to_owned()).collect(),
            },
            ..PhpSettings::default()
        }
    }

    #[test]
    fn each_field_follows_its_rule_on_effective_values() {
        // (settings, refused field)
        let cases = [
            (PhpSettings::default(), None),
            (
                PhpSettings {
                    ini: PhpIni::defaults(),
                    fpm: FpmPool::defaults(),
                    ..PhpSettings::default()
                },
                None,
            ),
            (ini(|i| i.memory_limit_mb = Some(-1)), None),
            (ini(|i| i.memory_limit_mb = Some(16)), None),
            (
                ini(|i| i.memory_limit_mb = Some(15)),
                Some("memory_limit_mb"),
            ),
            (
                ini(|i| i.memory_limit_mb = Some(0)),
                Some("memory_limit_mb"),
            ),
            (
                ini(|i| i.memory_limit_mb = Some(65_537)),
                Some("memory_limit_mb"),
            ),
            // PHP's default post_max_size (8 MB) is below a 64 MB upload.
            (
                ini(|i| i.upload_max_filesize_mb = Some(64)),
                Some("post_max_size_mb"),
            ),
            (
                ini(|i| {
                    i.upload_max_filesize_mb = Some(64);
                    i.post_max_size_mb = Some(64);
                }),
                None,
            ),
            (
                ini(|i| i.post_max_size_mb = Some(1)),
                Some("post_max_size_mb"),
            ),
            (
                ini(|i| i.upload_max_filesize_mb = Some(0)),
                Some("upload_max_filesize_mb"),
            ),
            (ini(|i| i.max_execution_time = Some(86_400)), None),
            (
                ini(|i| i.max_execution_time = Some(86_401)),
                Some("max_execution_time"),
            ),
            (
                ini(|i| i.max_input_time = Some(86_401)),
                Some("max_input_time"),
            ),
            (ini(|i| i.max_input_vars = Some(0)), Some("max_input_vars")),
            (
                ini(|i| i.date_timezone = Some("America/Argentina/Buenos_Aires".into())),
                None,
            ),
            (ini(|i| i.date_timezone = Some("Etc/GMT+5".into())), None),
            (
                ini(|i| i.date_timezone = Some("UTC\ndisplay_errors=1".into())),
                Some("date_timezone"),
            ),
            (
                ini(|i| i.date_timezone = Some("Asia/../x".into())),
                Some("date_timezone"),
            ),
            (
                ini(|i| i.date_timezone = Some("\"UTC\"".into())),
                Some("date_timezone"),
            ),
            (
                ini(|i| i.date_timezone = Some(String::new())),
                Some("date_timezone"),
            ),
            // Below the generated max_spare_servers (3).
            (fpm(|f| f.max_children = Some(2)), Some("max_spare_servers")),
            // Only `dynamic` orders these.
            (
                fpm(|f| {
                    f.pm = Some(PmMode::Static);
                    f.max_children = Some(2);
                }),
                None,
            ),
            (
                fpm(|f| f.min_spare_servers = Some(3)),
                Some("start_servers"),
            ),
            (
                fpm(|f| {
                    f.min_spare_servers = Some(3);
                    f.start_servers = Some(3);
                }),
                None,
            ),
            (
                fpm(|f| f.max_spare_servers = Some(6)),
                Some("max_spare_servers"),
            ),
            (
                fpm(|f| {
                    f.max_children = Some(10);
                    f.min_spare_servers = Some(4);
                    f.max_spare_servers = Some(3);
                }),
                Some("min_spare_servers"),
            ),
            (
                fpm(|f| f.request_terminate_timeout = Some(86_401)),
                Some("request_terminate_timeout"),
            ),
            (fpm(|f| f.max_children = Some(0)), Some("max_children")),
            (ext(&["redis", "pdo_pgsql"], &["xsl"]), None),
            (ext(&["xsl"], &["xsl"]), Some("disable")),
            (ext(&["../x"], &[]), Some("enable")),
            (ext(&[], &["Intl"]), Some("disable")),
        ];
        for (settings, refused) in cases {
            let result = settings.validate();
            assert_eq!(
                result.as_ref().err().map(|invalid| invalid.field.as_str()),
                refused,
                "{settings:?}: {result:?}"
            );
        }
    }

    #[test]
    fn the_directives_allow_only_plain_key_value_lines() {
        for text in [
            "",
            "opcache.jit = tracing\n\nsession.save_path = \"/tmp/x\"\r\n",
            "xdebug.mode=debug\n  ",
            "error_log = 'a b'\tdisplay_startup_errors = 1",
            "extension_dir = /elsewhere",
            "x = \"it's\" ; and 'that'",
            "x = 1 ; a trailing comment",
            "x = \"${HOME}/bin\"",
            "x = \"cost $5\"",
        ] {
            assert_eq!(check_directives(text), Ok(()), "{text:?}");
        }
        for text in [
            "[PHP]",
            "memory_limit = 1G\n[HOST=x.test]",
            "extension=redis",
            "  Zend_Extension = /tmp/evil.so",
            "EXTENSION = x",
            "no equals sign",
            "= value",
            "1key = x",
            "a b = c",
            "\" extension = x",
            "include_path = \"open",
            "x = it's",
            "x = '\"' \"",
            "x = \"a\\\" b",
            "x = 'a\"b'",
            "x = 1\u{0}",
            "x = 1\ry = 2",
            "; a comment",
            "; a = b",
            "x = 1 ; it's",
            // After `$`, PHP reads a quote as a plain character.
            "x = $' '",
            "x = $\" \"",
            "x = $\\' '",
            "x = ${a",
            "x = 1 ; $5",
            "x = 'a$'",
            "x = \"${a\"",
            "x = \"${ab:-\\}\"",
            "x = \"${ab:-$}\"",
            "x = \"${a b}\"",
            "x = \"${}\"",
        ] {
            let error = check_directives(text).unwrap_err();
            assert_eq!(error.field, "directives", "{text:?}");
        }
        let line = "k = v\n";
        let full = line.repeat(MAX_DIRECTIVES_BYTES / line.len());
        assert_eq!(check_directives(&full), Ok(()));
        let over = format!("{full}{}", "x = 1\n");
        assert!(over.len() > MAX_DIRECTIVES_BYTES);
        assert!(check_directives(&over).is_err());
    }

    #[test]
    fn only_lines_with_values_set_are_stored_and_a_bad_store_names_its_file() {
        let root = TempDir::new("php-settings");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        let path = store_path(&paths);

        assert_eq!(get(&paths, "8.5").unwrap(), PhpSettings::default());
        assert!(!paths.data.exists());
        assert!(get(&paths, "8.5.13").is_err());
        assert!(get(&paths, "../8.5").is_err());

        let chosen = PhpSettings {
            ini: PhpIni {
                memory_limit_mb: Some(512),
                ..PhpIni::default()
            },
            extensions: ExtensionChoices {
                disable: BTreeSet::from(["xsl".to_owned()]),
                ..ExtensionChoices::default()
            },
            ..PhpSettings::default()
        };
        save(&paths, "8.5", &chosen).unwrap();
        save(&paths, "8.4", &PhpSettings::default()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\"8.5\":{\"ini\":{\"memory_limit_mb\":512},\"extensions\":{\"disable\":[\"xsl\"]}}}\n"
        );
        assert_eq!(get(&paths, "8.5").unwrap(), chosen);

        assert!(save(&paths, "8.5", &ini(|i| i.memory_limit_mb = Some(1))).is_err());
        assert!(save(&paths, "9.9", &chosen).is_err());
        assert_eq!(get(&paths, "8.5").unwrap(), chosen);

        save(&paths, "8.5", &PhpSettings::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");

        // Any bad store is an error naming the file.
        for text in [
            r#"{"8.5":{"ini":{"memory_limit_mb":512,"extension":"x"}}}"#,
            r#"{"8.5":{"listen":"0.0.0.0:9000"}}"#,
            r#"{"9.9":{}}"#,
            r#"{"8.5":{"directives":"extension=evil"}}"#,
            r#"{"8.5":{"fpm":{"pm":"sometimes"}}}"#,
            "[]",
        ] {
            fs::write(&path, text).unwrap();
            let error = load(&paths).unwrap_err();
            assert!(
                error.to_string().contains(&path.display().to_string()),
                "{text}: {error}"
            );
        }
    }

    #[test]
    fn a_set_reads_each_value_into_its_typed_field() {
        let set = |key: &str, value: &str| {
            let mut ini = PhpIni {
                max_input_vars: Some(5_000),
                ..PhpIni::default()
            };
            set_ini(&mut ini, key, value).map(|()| ini)
        };
        let accepted = [
            (
                "memory_limit",
                "256M",
                PhpIni {
                    memory_limit_mb: Some(256),
                    ..PhpIni::default()
                },
            ),
            (
                "memory_limit",
                "-1",
                PhpIni {
                    memory_limit_mb: Some(-1),
                    ..PhpIni::default()
                },
            ),
            (
                "memory_limit",
                "2g",
                PhpIni {
                    memory_limit_mb: Some(2_048),
                    ..PhpIni::default()
                },
            ),
            (
                "post_max_size",
                "64",
                PhpIni {
                    post_max_size_mb: Some(64),
                    ..PhpIni::default()
                },
            ),
            (
                "max_execution_time",
                "0",
                PhpIni {
                    max_execution_time: Some(0),
                    ..PhpIni::default()
                },
            ),
            (
                "display_errors",
                "off",
                PhpIni {
                    display_errors: Some(false),
                    ..PhpIni::default()
                },
            ),
            (
                "opcache.enable",
                "On",
                PhpIni {
                    opcache_enable: Some(true),
                    ..PhpIni::default()
                },
            ),
            (
                "error_reporting",
                "no_deprecated",
                PhpIni {
                    error_reporting: Some(ErrorReporting::NoDeprecated),
                    ..PhpIni::default()
                },
            ),
            (
                "date.timezone",
                "Asia/Yangon",
                PhpIni {
                    date_timezone: Some("Asia/Yangon".into()),
                    ..PhpIni::default()
                },
            ),
        ];
        for (key, value, mut expected) in accepted {
            expected.max_input_vars = Some(5_000);
            assert_eq!(set(key, value), Ok(expected), "{key} {value}");
        }
        assert_eq!(set("max_input_vars", "default"), Ok(PhpIni::default()));

        // (key, value, field named)
        for (key, value, field) in [
            ("extension", "redis", "key"),
            ("memory_limit_mb", "256", "key"),
            ("listen", "0.0.0.0:9000", "key"),
            ("memory_limit", "lots", "memory_limit"),
            ("memory_limit", "256K", "memory_limit"),
            ("memory_limit", "+256M", "memory_limit"),
            ("upload_max_filesize", "-1", "upload_max_filesize"),
            ("max_execution_time", "30s", "max_execution_time"),
            ("display_errors", "maybe", "display_errors"),
            ("error_reporting", "E_ALL", "error_reporting"),
            ("date.timezone", "UTC\nextension=x", "date.timezone"),
        ] {
            assert_eq!(set(key, value).unwrap_err().field, field, "{key} {value}");
        }
        let mut ini = PhpIni::default();
        set_ini(&mut ini, "memory_limit", "4194304G").unwrap();
        assert!(ini.validate().is_err());
    }

    #[test]
    fn an_extension_choice_follows_its_class() {
        let build = [
            ("pdo", ExtensionClass::Builtin),
            ("curl", ExtensionClass::Default),
            ("soap", ExtensionClass::Optional),
        ]
        .map(|(name, class)| ExtensionInfo {
            name: name.to_owned(),
            class,
            enabled: false,
        });
        let mut settings = PhpSettings::default();
        choose_extension(&mut settings, &build, "curl", false).unwrap();
        choose_extension(&mut settings, &build, "soap", true).unwrap();
        assert_eq!(settings, ext(&["soap"], &["curl"]));
        choose_extension(&mut settings, &build, "curl", true).unwrap();
        choose_extension(&mut settings, &build, "soap", false).unwrap();
        assert_eq!(settings, PhpSettings::default());
        for (name, on) in [
            ("pdo", false),
            ("pdo", true),
            ("redis", true),
            ("../x", false),
        ] {
            assert!(choose_extension(&mut settings, &build, name, on).is_err());
        }
        assert_eq!(settings, PhpSettings::default());
    }

    #[test]
    fn the_php_check_reads_the_module_list_and_fails_on_any_complaint() {
        let listing = "[PHP Modules]\nCore\ncurl\ndate\nPDO\npdo_mysql\nZend OPcache\n\n\
                       [Zend Modules]\nZend OPcache\n\n";
        let expected = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        let verdict = |success, stdout: &str, stderr: &str, names: &[&str]| {
            check_module_list(success, stdout, stderr, &expected(names))
        };
        assert!(verdict(true, listing, "", &["curl", "pdo", "opcache", "pdo_mysql"]).is_ok());
        assert!(verdict(true, listing, "\n", &[]).is_ok());

        let error = verdict(true, listing, "", &["curl", "soap", "intl"]).unwrap_err();
        assert!(
            error.to_string().ends_with("not loaded: soap, intl"),
            "{error}"
        );

        for stderr in [
            "PHP Warning:  Failed to set memory limit to 0 bytes in Unknown on line 0\n",
            "PHP Warning:  PHP Startup: Unable to load dynamic library 'nope'\n",
            "PHP:  syntax error, unexpected end of file in /x/php-8.5.ini on line 9\n",
        ] {
            let error = verdict(true, listing, stderr, &["curl"]).unwrap_err();
            assert!(
                error.to_string().contains("PHP refused the settings"),
                "{error}"
            );
        }
        for stdout in [
            format!("\nWarning: PHP Startup: Unable to load dynamic library 'x'\n{listing}"),
            listing.replace("date\n", "date\nWarning: something: here\n"),
        ] {
            assert!(verdict(true, &stdout, "", &["curl"]).is_err(), "{stdout}");
        }
        assert!(verdict(true, "", "", &[]).is_err());
        assert!(verdict(false, listing, "", &["curl"]).is_err());
    }
}
