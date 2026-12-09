//! The app's own update notice (D33, narrowing D10 for v1): one GET of
//! [`LATEST_URL`] per app start through the downloader's [`Transport`]
//! (no redirect followed, [`TIMEOUT`], the body never read), after
//! `policy.check_first`. Accepted only when the answer is a 302 whose
//! `Location` is exactly [`RELEASE_TAG_URL`] followed by `v<X.Y.Z>`; the
//! notice's URL is rebuilt from the parsed version, never taken from the
//! response. Nothing is downloaded or installed, and the request carries
//! no identifier, cookie or data.

use std::time::Duration;

use serde::Serialize;
use url::Url;

use crate::download::policy::TransportPolicy;
use crate::download::transport::{Request, Response, Transport};
use crate::error::Result;

/// GitHub's latest-release address of this app's repository.
pub const LATEST_URL: &str = "https://github.com/ckm-php/ckm-dev/releases/latest";

/// What a release page's address starts with; the tag follows.
pub const RELEASE_TAG_URL: &str = "https://github.com/ckm-php/ckm-dev/releases/tag/";

/// The whole check.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The only answer that carries a tag: GitHub's redirect to the release.
const FOUND: u16 = 302;

/// The most digits one version part may have, so every accepted part fits
/// a `u64` and no answer can make the comparison overflow.
const MAX_DIGITS: usize = 9;

/// A newer release of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppUpdate {
    /// `X.Y.Z`, without the `v`.
    pub version: String,
    /// The release page, rebuilt from `version`.
    pub url: String,
}

/// `X.Y.Z` as numbers, compared part by part.
type Version = (u64, u64, u64);

/// The notice the answer to [`LATEST_URL`] gives, for an app at version
/// `current`: `None` for anything but a 302 to a `v<X.Y.Z>` tag newer
/// than `current`.
pub fn notice(status: u16, location: Option<&str>, current: &str) -> Option<AppUpdate> {
    if status != FOUND {
        return None;
    }
    // Compared as raw text, never parsed as a URL: a parser would accept
    // and normalise forms (case, dots, escapes) this check must refuse.
    let tag = location?.strip_prefix(RELEASE_TAG_URL)?;
    let latest = parse_version(tag.strip_prefix('v')?)?;
    let current = parse_version(current)?;
    (latest > current).then(|| release(latest))
}

/// The release page of `version` (`X.Y.Z`), rebuilt from its parsed
/// numbers; `None` when `version` is not exactly that form. What the
/// window and the tray open.
pub fn release_url(version: &str) -> Option<String> {
    parse_version(version).map(|version| release(version).url)
}

/// Asks `url` (always [`LATEST_URL`] outside tests) once and returns the
/// [`notice`]. An error is the transport's or the policy's; the caller
/// shows nothing and logs one line.
pub fn check(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    url: &Url,
    current: &str,
) -> Result<Option<AppUpdate>> {
    policy.check_first(url)?;
    let Response {
        status, location, ..
    } = transport.get(&Request {
        url,
        total_timeout: Some(TIMEOUT),
    })?;
    // The body is dropped unread.
    Ok(notice(status, location.as_deref(), current))
}

fn release((major, minor, patch): Version) -> AppUpdate {
    let version = format!("{major}.{minor}.{patch}");
    AppUpdate {
        url: format!("{RELEASE_TAG_URL}v{version}"),
        version,
    }
}

/// Exactly three dot-separated parts of ASCII digits, nothing before or
/// after: no sign, no leading zero, no pre-release or build suffix.
fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let version = (
        parse_part(parts.next()?)?,
        parse_part(parts.next()?)?,
        parse_part(parts.next()?)?,
    );
    parts.next().is_none().then_some(version)
}

fn parse_part(text: &str) -> Option<u64> {
    let digits = !text.is_empty()
        && text.len() <= MAX_DIGITS
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    if !digits {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::transport::{FakeReply, FakeTransport};
    use crate::error::Error;
    use crate::paths::{BuildKind, Profile};

    const CURRENT: &str = "1.2.3";

    fn tag(tag: &str) -> String {
        format!("{RELEASE_TAG_URL}{tag}")
    }

    fn policy() -> TransportPolicy {
        TransportPolicy::for_build(BuildKind::Release, Profile::Standard)
    }

    #[test]
    fn a_newer_v_tag_gives_a_notice_whose_url_is_rebuilt() {
        for (location, version) in [
            (tag("v1.2.4"), "1.2.4"),
            (tag("v1.3.0"), "1.3.0"),
            (tag("v2.0.0"), "2.0.0"),
            (tag("v1.10.0"), "1.10.0"),
        ] {
            assert_eq!(
                notice(302, Some(&location), CURRENT),
                Some(AppUpdate {
                    version: version.to_owned(),
                    url: tag(&format!("v{version}")),
                }),
                "{location}"
            );
        }
        assert_eq!(
            release_url("1.2.4").as_deref(),
            Some(tag("v1.2.4").as_str())
        );
        assert_eq!(release_url("1.2.4/../../evil"), None);
    }

    #[test]
    fn anything_but_a_302_to_a_newer_plain_v_tag_gives_nothing() {
        let newer = tag("v9.0.0");
        // Only a 302: never another redirect, a page or an error.
        for status in [200, 301, 303, 307, 308, 404, 500] {
            assert_eq!(notice(status, Some(&newer), CURRENT), None, "{status}");
        }
        assert_eq!(notice(302, None, CURRENT), None);

        let refused = [
            // Not newer.
            tag("v1.2.3"),
            tag("v1.2.2"),
            tag("v0.9.9"),
            // The runtime and catalog releases share the repository.
            tag("php-8.5.13-ck1"),
            tag("nginx-1.30.8-ck2"),
            tag("catalog-v1"),
            // Not exactly `v<X.Y.Z>`.
            tag("9.0.0"),
            tag("V9.0.0"),
            tag("v9.0"),
            tag("v9.0.0.0"),
            tag("v9.0.0-rc1"),
            tag("v9.0.0+build"),
            tag("v+9.0.0"),
            tag("v09.0.0"),
            tag("v9.0.0/"),
            tag("v9.0.0\n"),
            tag("v9.0.0?x=1"),
            tag("v9.0.0#x"),
            tag("v9..0"),
            tag("v9.0.0000000000"),
            tag("v９.0.0"),
            // Another host, scheme, repository or path, or a relative one.
            "https://github.com.evil.com/ckm-php/ckm-dev/releases/tag/v9.0.0".to_owned(),
            "https://evil.com/ckm-php/ckm-dev/releases/tag/v9.0.0".to_owned(),
            "http://github.com/ckm-php/ckm-dev/releases/tag/v9.0.0".to_owned(),
            "https://GitHub.com/ckm-php/ckm-dev/releases/tag/v9.0.0".to_owned(),
            "https://github.com/other/ckm-dev/releases/tag/v9.0.0".to_owned(),
            "https://github.com/ckm-php/ckm-dev/releases/download/v9.0.0".to_owned(),
            "https://github.com/ckm-php/ckm-dev/releases/tag/x/v9.0.0".to_owned(),
            "/ckm-php/ckm-dev/releases/tag/v9.0.0".to_owned(),
            format!(" {}", tag("v9.0.0")),
        ];
        for location in refused {
            assert_eq!(notice(302, Some(&location), CURRENT), None, "{location:?}");
        }

        // A build whose own version is not plain `X.Y.Z` shows nothing.
        assert_eq!(notice(302, Some(&newer), "1.2.3-dev"), None);
    }

    #[test]
    fn the_check_asks_once_within_its_limit_and_never_past_the_policy() {
        let latest = Url::parse(LATEST_URL).unwrap();

        let transport = FakeTransport::new();
        transport.reply(LATEST_URL, FakeReply::redirect(302, &tag("v9.0.0")));
        let found = check(&transport, &policy(), &latest, CURRENT).unwrap();
        assert_eq!(found.map(|update| update.version).as_deref(), Some("9.0.0"));
        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, LATEST_URL);
        assert_eq!(requests[0].total_timeout, Some(TIMEOUT));

        // No release yet (404), or a page instead of the redirect: nothing.
        let transport = FakeTransport::new();
        assert_eq!(
            check(&transport, &policy(), &latest, CURRENT).unwrap(),
            None
        );
        transport.reply(LATEST_URL, FakeReply::ok(b"<html>".to_vec()));
        assert_eq!(
            check(&transport, &policy(), &latest, CURRENT).unwrap(),
            None
        );

        // A URL the policy refuses is never requested.
        let transport = FakeTransport::new();
        let elsewhere = Url::parse("https://evil.com/ckm-php/ckm-dev/releases/latest").unwrap();
        let refused = check(&transport, &policy(), &elsewhere, CURRENT).unwrap_err();
        assert!(matches!(refused, Error::UrlRefused { .. }), "{refused:?}");
        assert!(transport.requests().is_empty());
    }
}
