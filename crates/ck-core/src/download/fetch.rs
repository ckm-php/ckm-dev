//! Fetching with redirect checks, size caps and hashing to a `.part` file. Redirects are followed
//! here so each hop passes the policy; errors show only redacted URLs.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use url::{SyntaxViolation, Url};

use crate::catalog::schema::{Artifact, RuntimeName, RuntimeVersion, Sha256Digest};
use crate::download::policy::{MAX_REDIRECTS, TransportPolicy, redact};
use crate::download::transport::{Request, Response, Transport, artifact_timeout};
use crate::download::verified::{PartFile, VerifiedFile};
use crate::error::{Error, Result};
use crate::layout;
use crate::paths::Paths;

const CHUNK_BYTES: usize = 64 * 1024;

const RETRY_PAUSE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};

/// Downloads `artifact` into a new 0600 file and returns it once SHA-256 and size match the pins;
/// any failure removes it. The caller holds the version's lock.
pub(crate) fn fetch_artifact(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    paths: &Paths,
    name: &RuntimeName,
    version: &RuntimeVersion,
    artifact: &Artifact,
) -> Result<VerifiedFile> {
    let pin = Pin {
        url: &artifact.url,
        sha256: &artifact.sha256,
        size: artifact.size,
    };
    let path = paths.new_part_file(name, version);
    let (file, part) = fetch_to(transport, policy, paths, &pin, path)?;
    Ok(VerifiedFile {
        file,
        part,
        format: artifact.format,
    })
}

/// A checked download kept until dropped, for a file another process reads by path.
#[derive(Debug)]
pub struct PinnedFile {
    part: PartFile,
}

impl PinnedFile {
    pub fn path(&self) -> &Path {
        self.part.path()
    }
}

/// Like [`fetch_artifact`], for a file that is not a runtime archive.
pub(crate) fn fetch_pinned(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    paths: &Paths,
    url: &str,
    sha256: &Sha256Digest,
    size: u64,
    path: PathBuf,
) -> Result<PinnedFile> {
    let pin = Pin { url, sha256, size };
    let (file, part) = fetch_to(transport, policy, paths, &pin, path)?;
    drop(file);
    Ok(PinnedFile { part })
}

struct Pin<'a> {
    url: &'a str,
    sha256: &'a Sha256Digest,
    size: u64,
}

/// Shared by both fetches. A failure before the 200 response is retried once; the file is removed
/// on any failure.
fn fetch_to(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    paths: &Paths,
    pin: &Pin<'_>,
    path: PathBuf,
) -> Result<(File, PartFile)> {
    // Check before anything is written; on Windows the data folder's DACL applies.
    #[cfg(unix)]
    layout::check_private_dir(&paths.downloads_dir())?;
    #[cfg(not(unix))]
    let _ = paths;

    let first = parse_strict_url(pin.url)?;
    let shown = redact(&first);
    let budget = Budget {
        started: Instant::now(),
        total: artifact_timeout(pin.size),
    };
    let (_, response) = match follow(transport, policy, &first, budget) {
        Err(Error::DownloadFailed { .. }) => {
            thread::sleep(RETRY_PAUSE);
            follow(transport, policy, &first, budget)
        }
        outcome => outcome,
    }?;
    if let Some(announced) = response.content_length
        && announced != pin.size
    {
        return Err(Error::SizeMismatch {
            url: shown,
            expected: pin.size,
            detail: format!("the server announces {announced} bytes"),
        });
    }

    let mut file = layout::private_file_options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| Error::io("create", &path, e))?;
    // Only after `create_new`, so the guard never removes a file we did not create.
    let part = PartFile { path };
    match write_checked(response.body, &mut file, &part, pin, &shown) {
        Ok(()) => Ok((file, part)),
        Err(error) => {
            // The handle closes first, which Windows needs.
            drop(file);
            drop(part);
            Err(error)
        }
    }
}

/// Fetches into memory, capped at `max_bytes` and `total_timeout`. For the catalog, which is
/// signature-checked instead of pinned.
pub(crate) fn fetch_bytes(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    url: &str,
    max_bytes: usize,
    total_timeout: Duration,
) -> Result<Vec<u8>> {
    let first = parse_strict_url(url)?;
    let budget = Budget {
        started: Instant::now(),
        total: total_timeout,
    };
    let (last, response) = follow(transport, policy, &first, budget)?;
    let shown = redact(&last);
    let too_big = || Error::DownloadFailed {
        url: shown.clone(),
        reason: format!("it is over the {max_bytes}-byte limit"),
    };

    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if response
        .content_length
        .is_some_and(|announced| announced > limit)
    {
        return Err(too_big());
    }
    // One byte over the limit is enough to refuse.
    let mut body = response.body.take(limit.saturating_add(1));
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes)
        .map_err(|e| read_failed(&shown, &e))?;
    if bytes.len() > max_bytes {
        return Err(too_big());
    }
    Ok(bytes)
}

/// Follows allowed redirects, checking each URL before requesting it.
fn follow(
    transport: &dyn Transport,
    policy: &TransportPolicy,
    first: &Url,
    budget: Budget,
) -> Result<(Url, Response)> {
    policy.check_first(first)?;
    let mut current = first.clone();
    let mut redirects = 0;
    loop {
        let response = transport.get(&Request {
            url: &current,
            total_timeout: Some(budget.left(first)?),
        })?;
        let status = response.status;
        if status == 200 {
            return Ok((current, response));
        }
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(failed(&current, format!("the server answered {status}")));
        }
        if redirects == MAX_REDIRECTS {
            return Err(failed(
                first,
                format!("it redirects more than {MAX_REDIRECTS} times"),
            ));
        }
        let Some(location) = response.location.as_deref() else {
            return Err(failed(
                &current,
                format!("the server answered {status} without a Location"),
            ));
        };
        let next = parse_location(&current, location)?;
        policy.check_redirect(&current, &next)?;
        redirects += 1;
        current = next;
    }
}

fn write_checked(
    body: Box<dyn Read>,
    file: &mut File,
    part: &PartFile,
    pin: &Pin<'_>,
    shown: &str,
) -> Result<()> {
    let expected = pin.size;
    let size_mismatch = |detail: String| Error::SizeMismatch {
        url: shown.to_owned(),
        expected,
        detail,
    };

    // One byte over the limit is enough to refuse.
    let mut body = body.take(expected.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; CHUNK_BYTES];
    let mut received: u64 = 0;
    loop {
        let read = match body.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(read_failed(shown, &e)),
        };
        received += read as u64;
        if received > expected {
            return Err(size_mismatch("the body is longer".to_owned()));
        }
        let bytes = &chunk[..read];
        hasher.update(bytes);
        file.write_all(bytes)
            .map_err(|e| Error::io("write", part.path(), e))?;
    }
    if received < expected {
        return Err(size_mismatch(format!(
            "the body ended after {received} bytes"
        )));
    }

    // Both digests are public, so a plain compare is fine.
    let actual: [u8; 32] = hasher.finalize().into();
    if actual != *pin.sha256.as_bytes() {
        return Err(Error::ChecksumMismatch {
            url: shown.to_owned(),
            expected: pin.sha256.to_string(),
            actual: Sha256Digest::from_bytes(actual).to_string(),
        });
    }
    Ok(())
}

/// A time limit across all hops.
#[derive(Clone, Copy)]
struct Budget {
    started: Instant,
    total: Duration,
}

impl Budget {
    /// What is left for the next request; [`Error::DownloadFailed`] once
    /// nothing is. `first` names the fetch in the error.
    fn left(&self, first: &Url) -> Result<Duration> {
        let left = self.total.saturating_sub(self.started.elapsed());
        if left.is_zero() {
            Err(failed(
                first,
                format!("it took longer than {:?}", self.total),
            ))
        } else {
            Ok(left)
        }
    }
}

enum Unparsed {
    Invalid(url::ParseError),
    Corrected(Url, SyntaxViolation),
}

impl Unparsed {
    /// The URL is never echoed: it may hold a token.
    fn refused(self, unreadable: String) -> Error {
        match self {
            Self::Invalid(error) => Error::UrlRefused {
                url: unreadable,
                reason: format!("it is not a valid URL ({error})"),
            },
            Self::Corrected(url, violation) => Error::UrlRefused {
                url: redact(&url),
                reason: format!("it is not written strictly ({violation})"),
            },
        }
    }
}

/// Refuses any syntax the `url` crate would have to correct.
fn parse_strict(text: &str, base: Option<&Url>) -> Result<Url, Unparsed> {
    let violation = Cell::new(None);
    let record = |found: SyntaxViolation| {
        if violation.get().is_none() {
            violation.set(Some(found));
        }
    };
    let url = Url::options()
        .base_url(base)
        .syntax_violation_callback(Some(&record))
        .parse(text)
        .map_err(Unparsed::Invalid)?;
    match violation.get() {
        Some(found) => Err(Unparsed::Corrected(url, found)),
        None => Ok(url),
    }
}

/// Strict parse of a first URL, also used when parsing the catalog.
pub(crate) fn parse_strict_url(text: &str) -> Result<Url> {
    parse_strict(text, None).map_err(|unparsed| unparsed.refused("the download URL".to_owned()))
}

fn parse_location(current: &Url, location: &str) -> Result<Url> {
    parse_strict(location, Some(current))
        .map_err(|unparsed| unparsed.refused(format!("the redirect from {}", redact(current))))
}

fn failed(url: &Url, reason: String) -> Error {
    Error::DownloadFailed {
        url: redact(url),
        reason,
    }
}

/// Keeps only the error kind: the message could hold the full URL.
fn read_failed(shown: &str, error: &io::Error) -> Error {
    Error::DownloadFailed {
        url: shown.to_owned(),
        reason: format!("reading the body failed: {}", error.kind()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::catalog::schema::{Arch, ArchiveFormat, Os};
    use crate::download::transport::{CATALOG_TIMEOUT, FakeReply, FakeTransport};
    use crate::paths::{BuildKind, Profile};
    use crate::test_support::TempDir;

    // Every query and userinfo holds SECRET, which no error may show.
    const CATALOG: &str =
        "https://github.com/o/r/releases/download/catalog/catalog-v1.json?token=SECRET";
    const ASSET: &str = "https://github.com/o/r/releases/download/v8.4.3/php.tar.gz?token=SECRET";
    // Shaped like GitHub's signed asset URLs.
    const SIGNED: &str = "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r&sv=2018-11-09&se=2026-11-19T10%3A00%3A00Z&rscd=attachment%3B+filename%3Dphp.tar.gz&sig=SECRET%2Bx%3D&jwt=SECRET.part_two-three";
    const CATALOG_CAP: usize = 64;

    fn release() -> TransportPolicy {
        TransportPolicy::for_build(BuildKind::Release, Profile::Standard)
    }

    fn get_catalog(transport: &FakeTransport, policy: &TransportPolicy) -> Result<Vec<u8>> {
        fetch_bytes(transport, policy, CATALOG, CATALOG_CAP, CATALOG_TIMEOUT)
    }

    fn requested(transport: &FakeTransport) -> Vec<String> {
        transport
            .requests()
            .into_iter()
            .map(|request| request.url)
            .collect()
    }

    fn assert_hides_secrets(error: &Error) {
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("SECRET"), "{text}");
        }
    }

    fn assert_refused(result: Result<Vec<u8>>, case: &str) {
        let error = result.unwrap_err();
        assert!(
            matches!(error, Error::UrlRefused { .. }),
            "{case}: {error:?}"
        );
        assert_hides_secrets(&error);
    }

    #[test]
    fn a_redirect_the_policy_refuses_is_never_requested() {
        let refused = [
            "https://evil.example/catalog-v1.json?token=SECRET",
            "//evil.example/catalog-v1.json?token=SECRET",
            "/o/r/releases/download/catalog/other.json?token=SECRET",
            "https://objects.githubusercontent.com:8443/c?sig=SECRET",
            "https://SECRET@objects.githubusercontent.com/c?sig=SECRET",
            "https://objects.githubusercontent.com:99999/c?sig=SECRET",
            "https://objects.githubusercontent.com\\c?sig=SECRET",
        ];
        for location in refused {
            let transport = FakeTransport::new();
            transport.reply(CATALOG, FakeReply::redirect(302, location));
            assert_refused(get_catalog(&transport, &release()), location);
            assert_eq!(requested(&transport), [CATALOG], "{location}");
        }

        // The loopback server is allowed only in the test profile, never from HTTPS.
        let test_profile = TransportPolicy::for_build(BuildKind::Debug, Profile::Isolated);
        let local = "http://127.0.0.1:8080/catalog-v1.json?token=SECRET";
        let local_v6 = "http://[::1]:8080/catalog-v1.json?token=SECRET";
        let transport = FakeTransport::new();
        transport.reply(CATALOG, FakeReply::redirect(301, local));
        for direct in [local, local_v6] {
            transport.reply(direct, FakeReply::ok(b"catalog".to_vec()));
            let bytes = fetch_bytes(
                &transport,
                &test_profile,
                direct,
                CATALOG_CAP,
                CATALOG_TIMEOUT,
            );
            assert_eq!(bytes.unwrap(), b"catalog", "{direct}");
        }
        assert_refused(get_catalog(&transport, &test_profile), "HTTPS to HTTP");
        assert_eq!(requested(&transport), [local, local_v6, CATALOG]);
    }

    #[test]
    fn a_first_url_that_needs_correcting_is_refused_unrequested() {
        let transport = FakeTransport::new();
        for url in [
            "https://github.com\\o\\r\\catalog-v1.json?token=SECRET",
            " https://github.com/o/r/catalog-v1.json?token=SECRET",
            "https://github.com/o/r/cat\talog-v1.json?token=SECRET",
            "github.com/o/r/catalog-v1.json?token=SECRET",
        ] {
            let result = fetch_bytes(&transport, &release(), url, CATALOG_CAP, CATALOG_TIMEOUT);
            assert_refused(result, url);
        }
        assert!(transport.requests().is_empty());
    }

    fn hop(n: usize) -> String {
        format!("https://objects.githubusercontent.com/hop/{n}?sig=SECRET")
    }

    fn five_redirects(last: FakeReply) -> FakeTransport {
        let statuses: [u16; MAX_REDIRECTS] = [301, 302, 303, 307, 308];
        let transport = FakeTransport::new();
        let mut from = CATALOG.to_owned();
        for (n, status) in (1..).zip(statuses) {
            transport.reply(&from, FakeReply::redirect(status, &hop(n)));
            from = hop(n);
        }
        transport.reply(&from, last);
        transport
    }

    #[test]
    fn five_redirects_are_followed_and_a_sixth_is_not() {
        let mut expected = vec![CATALOG.to_owned()];
        expected.extend((1..=MAX_REDIRECTS).map(hop));

        let transport = five_redirects(FakeReply::ok(b"catalog".to_vec()));
        assert_eq!(get_catalog(&transport, &release()).unwrap(), b"catalog");
        assert_eq!(requested(&transport), expected);
        assert!(transport.requests().iter().all(|request| {
            request
                .total_timeout
                .is_some_and(|left| left <= CATALOG_TIMEOUT)
        }));

        let transport = five_redirects(FakeReply::redirect(302, &hop(MAX_REDIRECTS + 1)));
        let error = get_catalog(&transport, &release()).unwrap_err();
        assert!(matches!(error, Error::DownloadFailed { .. }), "{error:?}");
        assert_hides_secrets(&error);
        assert_eq!(requested(&transport), expected);
    }

    #[test]
    fn only_200_succeeds_and_only_the_five_redirect_statuses_redirect() {
        let failing = [
            FakeReply {
                status: 404,
                ..FakeReply::ok(b"not found".to_vec())
            },
            FakeReply {
                status: 206,
                ..FakeReply::ok(b"catalog".to_vec())
            },
            FakeReply::redirect(300, SIGNED),
            FakeReply::redirect(304, SIGNED),
            FakeReply {
                location: None,
                ..FakeReply::redirect(302, SIGNED)
            },
        ];
        for reply in failing {
            let transport = FakeTransport::new();
            transport.reply(CATALOG, reply.clone());
            transport.reply(SIGNED, FakeReply::ok(b"catalog".to_vec()));
            let error = get_catalog(&transport, &release()).unwrap_err();
            assert!(
                matches!(error, Error::DownloadFailed { .. }),
                "{reply:?}: {error:?}"
            );
            assert_hides_secrets(&error);
            assert_eq!(requested(&transport), [CATALOG], "{reply:?}");
        }
    }

    #[test]
    fn a_catalog_over_its_cap_fails() {
        let over = vec![b'x'; CATALOG_CAP + 1];
        let cases = [
            (FakeReply::ok(vec![b'x'; CATALOG_CAP]), true),
            (FakeReply::ok(over.clone()), false),
            (
                FakeReply {
                    content_length: None,
                    ..FakeReply::ok(over.clone())
                },
                false,
            ),
            (
                FakeReply {
                    content_length: Some(CATALOG_CAP as u64),
                    ..FakeReply::ok(over)
                },
                false,
            ),
        ];
        for (reply, fits) in cases {
            let transport = FakeTransport::new();
            transport.reply(CATALOG, reply.clone());
            match get_catalog(&transport, &release()) {
                Ok(bytes) => assert!(fits && bytes.len() == CATALOG_CAP, "{reply:?}"),
                Err(error) => {
                    assert!(
                        !fits && matches!(error, Error::DownloadFailed { .. }),
                        "{reply:?}: {error:?}"
                    );
                    assert_hides_secrets(&error);
                }
            }
        }
    }

    fn data_folder(root: &TempDir) -> Paths {
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        paths
    }

    fn leftovers(paths: &Paths) -> Vec<PathBuf> {
        fs::read_dir(paths.downloads_dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn archive_bytes() -> Vec<u8> {
        (0..2 * CHUNK_BYTES + 123)
            .map(|i| (i % 251) as u8)
            .collect()
    }

    fn pinned(body: &[u8]) -> Artifact {
        Artifact {
            os: Os::Linux,
            arch: Arch::X86_64,
            url: ASSET.to_owned(),
            sha256: Sha256Digest::of(body),
            size: body.len() as u64,
            format: ArchiveFormat::TarGz,
        }
    }

    fn github(reply: FakeReply) -> FakeTransport {
        let transport = FakeTransport::new();
        transport.reply(ASSET, FakeReply::redirect(302, SIGNED));
        transport.reply(SIGNED, reply);
        transport
    }

    fn download(
        transport: &FakeTransport,
        paths: &Paths,
        artifact: &Artifact,
    ) -> Result<VerifiedFile> {
        let name = RuntimeName::new("php").unwrap();
        let version = RuntimeVersion::new("8.4.3").unwrap();
        fetch_artifact(transport, &release(), paths, &name, &version, artifact)
    }

    #[test]
    fn a_download_off_its_pins_fails_and_leaves_no_file() {
        let root = TempDir::new("fetch");
        let paths = data_folder(&root);
        let body = archive_bytes();
        let size = body.len() as u64;
        let mut longer = body.clone();
        longer.push(0);
        let other_digest = Artifact {
            sha256: Sha256Digest::of(b"other bytes"),
            ..pinned(&body)
        };

        let cases = [
            (
                "one byte over, no Content-Length",
                FakeReply {
                    content_length: None,
                    ..FakeReply::ok(longer.clone())
                },
                pinned(&body),
                "size",
            ),
            (
                "one byte over the Content-Length it announced",
                FakeReply {
                    content_length: Some(size),
                    ..FakeReply::ok(longer)
                },
                pinned(&body),
                "size",
            ),
            (
                "cut short",
                FakeReply {
                    content_length: Some(size),
                    ..FakeReply::ok(body[..body.len() - 1].to_vec())
                },
                pinned(&body),
                "size",
            ),
            (
                "another Content-Length",
                FakeReply {
                    content_length: Some(size - 1),
                    ..FakeReply::ok(body.clone())
                },
                pinned(&body),
                "size",
            ),
            (
                "another digest",
                FakeReply::ok(body.clone()),
                other_digest,
                "checksum",
            ),
            (
                "a body that stalls",
                FakeReply {
                    content_length: Some(size),
                    body_error: Some(ErrorKind::TimedOut),
                    ..FakeReply::ok(body[..CHUNK_BYTES].to_vec())
                },
                pinned(&body),
                "download",
            ),
        ];
        for (case, reply, artifact, kind) in cases {
            let transport = github(reply);
            let error = download(&transport, &paths, &artifact).unwrap_err();
            let actual = match error {
                Error::SizeMismatch { .. } => "size",
                Error::ChecksumMismatch { .. } => "checksum",
                Error::DownloadFailed { .. } => "download",
                _ => "other",
            };
            assert_eq!(actual, kind, "{case}: {error:?}");
            assert_hides_secrets(&error);
            // Nothing is retried after the 200 response.
            assert_eq!(requested(&transport), [ASSET, SIGNED], "{case}");
            assert_eq!(leftovers(&paths), Vec::<PathBuf>::new(), "{case}");
        }
    }

    #[test]
    fn a_request_that_fails_is_tried_once_more_from_the_first_url() {
        let root = TempDir::new("fetch");
        let paths = data_folder(&root);
        let body = archive_bytes();

        let transport = github(FakeReply::ok(body.clone()));
        transport.fail(SIGNED, 1);
        let mut verified = download(&transport, &paths, &pinned(&body)).unwrap();
        let mut read = Vec::new();
        verified.reader().unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, body);
        assert_eq!(requested(&transport), [ASSET, SIGNED, ASSET, SIGNED]);
        drop(verified);

        let transport = FakeTransport::new();
        transport.fail(ASSET, 1);
        let error = download(&transport, &paths, &pinned(&body)).unwrap_err();
        assert!(
            matches!(&error, Error::DownloadFailed { reason, .. } if reason.contains("404")),
            "{error:?}"
        );
        assert_hides_secrets(&error);
        assert_eq!(requested(&transport), [ASSET, ASSET]);
        assert_eq!(leftovers(&paths), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_downloads_limit_grows_with_its_pinned_size() {
        assert_eq!(artifact_timeout(0), Duration::from_secs(600));
        assert_eq!(
            artifact_timeout(150_000_000),
            Duration::from_secs(600 + 3000)
        );
    }

    #[test]
    fn a_matching_download_is_a_private_file_read_through_its_own_handle() {
        let root = TempDir::new("fetch");
        let paths = data_folder(&root);
        let body = archive_bytes();
        let transport = github(FakeReply::ok(body.clone()));

        let mut verified = download(&transport, &paths, &pinned(&body)).unwrap();
        assert_eq!(verified.format(), ArchiveFormat::TarGz);
        assert_eq!(requested(&transport), [ASSET, SIGNED]);
        for request in transport.requests() {
            let left = request.total_timeout.expect("a total timeout");
            assert!(left <= artifact_timeout(body.len() as u64), "{left:?}");
        }
        let path = verified.part.path().to_path_buf();
        assert_eq!(leftovers(&paths), [path.as_path()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            // A file swapped in at the path is never read: bytes come through the hashing handle.
            fs::remove_file(&path).unwrap();
            fs::write(&path, b"swapped").unwrap();
        }
        for _ in 0..2 {
            let mut read = Vec::new();
            verified.reader().unwrap().read_to_end(&mut read).unwrap();
            assert_eq!(read, body);
        }

        drop(verified);
        assert_eq!(leftovers(&paths), Vec::<PathBuf>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_downloads_folder_that_is_not_private_is_refused_before_any_request() {
        use std::os::unix::fs::PermissionsExt;

        let root = TempDir::new("fetch");
        let paths = data_folder(&root);
        fs::set_permissions(paths.downloads_dir(), fs::Permissions::from_mode(0o755)).unwrap();
        let body = archive_bytes();
        let transport = github(FakeReply::ok(body.clone()));

        let error = download(&transport, &paths, &pinned(&body)).unwrap_err();
        assert!(matches!(error, Error::NotPrivate { .. }), "{error:?}");
        assert!(transport.requests().is_empty());
        assert_eq!(leftovers(&paths), Vec::<PathBuf>::new());
    }
}
