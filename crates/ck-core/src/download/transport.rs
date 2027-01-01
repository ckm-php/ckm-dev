//! The downloader's one HTTP call as a trait. Every decision about URLs, redirects, sizes and
//! statuses is made in `ck-core`.

use std::io::Read;
use std::time::Duration;

use url::Url;

use crate::error::Result;

/// Generous: a slow router's first lookup took over 10 s.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);

/// Connecting, TLS handshake included.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// From sending the request to the end of the response headers.
pub const HEADERS_TIMEOUT: Duration = Duration::from_secs(30);

/// Waiting for each read of the body: a stalled body fails after this long.
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The whole catalog fetch, every redirect hop included.
pub const CATALOG_TIMEOUT: Duration = Duration::from_secs(60);

/// 10 minutes plus the time `size` takes at 50 KB/s, since a trickling body never trips
/// [`READ_TIMEOUT`].
pub fn artifact_timeout(size: u64) -> Duration {
    Duration::from_secs((10 * 60u64).saturating_add(size / 50_000))
}

/// No `Debug`: the URL may carry a signed token.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub url: &'a Url,
    /// What is left of the fetch's limit.
    pub total_timeout: Option<Duration>,
}

/// The body is not decoded and redirects are not followed.
pub struct Response {
    pub status: u16,
    /// The raw `Location` header, which may be relative.
    pub location: Option<String>,
    pub content_length: Option<u64>,
    /// Reads fail with [`std::io::ErrorKind::TimedOut`] after
    /// [`READ_TIMEOUT`] without data.
    pub body: Box<dyn Read>,
}

/// Sends GET requests: no redirects, decoding, cookies or proxy. Errors carry redacted URLs.
pub trait Transport: Send + Sync {
    fn get(&self, request: &Request<'_>) -> Result<Response>;
}

#[cfg(test)]
pub(crate) use self::fake::{FakeReply, FakeTransport};

#[cfg(test)]
mod fake {
    use std::collections::HashMap;
    use std::io::{self, Cursor, Read};
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    use super::{Request, Response, Transport};
    use crate::download::policy::redact;
    use crate::error::{Error, Result};

    /// Scripted replies by URL (404 otherwise), with every request recorded.
    #[derive(Debug, Default)]
    pub(crate) struct FakeTransport {
        replies: Mutex<HashMap<String, FakeReply>>,
        requests: Mutex<Vec<FakeRequest>>,
        failures: Mutex<HashMap<String, usize>>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct FakeReply {
        pub(crate) status: u16,
        pub(crate) location: Option<String>,
        pub(crate) content_length: Option<u64>,
        pub(crate) body: Vec<u8>,
        /// After `body`, the reader fails with this instead of ending.
        pub(crate) body_error: Option<io::ErrorKind>,
    }

    impl FakeReply {
        pub(crate) fn ok(body: Vec<u8>) -> Self {
            Self {
                status: 200,
                location: None,
                content_length: Some(body.len() as u64),
                body,
                body_error: None,
            }
        }

        pub(crate) fn redirect(status: u16, location: &str) -> Self {
            Self {
                status,
                location: Some(location.to_owned()),
                ..Self::ok(Vec::new())
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct FakeRequest {
        pub(crate) url: String,
        pub(crate) total_timeout: Option<Duration>,
    }

    impl FakeTransport {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        pub(crate) fn reply(&self, url: &str, reply: FakeReply) {
            self.replies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(url.to_owned(), reply);
        }

        /// The next `times` requests for `url` get no response at all.
        pub(crate) fn fail(&self, url: &str, times: usize) {
            self.failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(url.to_owned(), times);
        }

        pub(crate) fn requests(&self) -> Vec<FakeRequest> {
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, request: &Request<'_>) -> Result<Response> {
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(FakeRequest {
                    url: request.url.as_str().to_owned(),
                    total_timeout: request.total_timeout,
                });
            if let Some(left) = self
                .failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(request.url.as_str())
                && *left > 0
            {
                *left -= 1;
                return Err(Error::DownloadFailed {
                    url: redact(request.url),
                    reason: "it timed out (resolve)".to_owned(),
                });
            }
            let reply = self
                .replies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(request.url.as_str())
                .cloned()
                .unwrap_or(FakeReply {
                    status: 404,
                    ..FakeReply::ok(Vec::new())
                });
            Ok(Response {
                status: reply.status,
                location: reply.location,
                content_length: reply.content_length,
                body: Box::new(FakeBody {
                    data: Cursor::new(reply.body),
                    error: reply.body_error,
                }),
            })
        }
    }

    struct FakeBody {
        data: Cursor<Vec<u8>>,
        error: Option<io::ErrorKind>,
    }

    impl Read for FakeBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match (self.data.read(buf)?, self.error) {
                (0, Some(kind)) if !buf.is_empty() => Err(io::Error::from(kind)),
                (read, _) => Ok(read),
            }
        }
    }
}
