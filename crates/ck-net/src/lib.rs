//! HTTPS for the downloader, [`HttpTransport`]: no redirects, proxy, cookies or decoding, OS trust
//! store; ck-core holds all policy. No error carries ureq's message, which may contain the full
//! URL.

use std::io::{self, Read};
use std::sync::Arc;
use std::time::Duration;

use ck_core::download::policy::{TransportPolicy, redact};
use ck_core::download::transport::{
    CONNECT_TIMEOUT, HEADERS_TIMEOUT, READ_TIMEOUT, RESOLVE_TIMEOUT, Request, Response, Transport,
};
use ck_core::error::escape_untrusted;
use ck_core::{Error, Result};
use ureq::http::HeaderMap;
use ureq::http::header::LOCATION;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, BodyReader};

/// HTTPS, plus loopback HTTP when the policy allows.
#[derive(Debug, Clone)]
pub struct HttpTransport {
    agent: Agent,
}

impl HttpTransport {
    /// An agent with ck-core's timeouts, HTTPS only unless `policy` allows loopback HTTP.
    pub fn new(policy: &TransportPolicy) -> Self {
        Self::with_read_timeout(policy, READ_TIMEOUT)
    }

    /// Private so only tests shorten the read limit.
    fn with_read_timeout(policy: &TransportPolicy, read_timeout: Duration) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let config = Agent::config_builder()
            .tls_config(tls)
            .https_only(!policy.allows_loopback_http())
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .accept_encoding("identity")
            .timeout_resolve(Some(RESOLVE_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(HEADERS_TIMEOUT))
            .timeout_per_read(Some(read_timeout))
            .build();
        Self {
            agent: Agent::new_with_config(config),
        }
    }
}

impl Transport for HttpTransport {
    /// One GET: redirects are returned, the body is streamed undecoded, `total_timeout` covers the
    /// body. Malformed `Content-Length` or `Location` fails.
    fn get(&self, request: &Request<'_>) -> Result<Response> {
        let url = request.url;
        let failed = |why: &str| Error::DownloadFailed {
            url: redact(url),
            reason: why.to_owned(),
        };
        // ureq would send URL credentials as `Authorization`; the policy refuses them earlier.
        if !url.username().is_empty() || url.password().is_some() {
            return Err(failed("the URL carries a user name or password"));
        }

        let mut builder = self.agent.get(url.as_str());
        if let Some(total) = request.total_timeout {
            builder = builder.config().timeout_global(Some(total)).build();
        }
        let response = builder.call().map_err(|e| failed(&reason(&e)))?;
        let status = response.status().as_u16();
        let location = location(response.headers()).map_err(failed)?;
        let body = response.into_body();
        Ok(Response {
            status,
            location,
            content_length: body.content_length(),
            body: Box::new(ResponseBody(body.into_reader())),
        })
    }
}

/// At most one, in visible ASCII.
fn location(headers: &HeaderMap) -> std::result::Result<Option<String>, &'static str> {
    let mut values = headers.get_all(LOCATION).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err("the server sent more than one Location");
    }
    value
        .to_str()
        .map(|value| Some(value.to_owned()))
        .map_err(|_| "the server sent a Location that is not visible ASCII")
}

/// Fixed words: some ureq errors print the URL or header values.
fn reason(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(phase) => format!("it timed out ({phase})"),
        ureq::Error::Io(error) => match tls_error(error) {
            Some(tls) => tls_failed(tls),
            None => error.kind().to_string(),
        },
        ureq::Error::Rustls(tls) => tls_failed(tls),
        ureq::Error::Tls(what) => tls_failed(what),
        ureq::Error::HostNotFound => "the host name did not resolve".to_owned(),
        ureq::Error::RequireHttpsOnly(_) => "only HTTPS is allowed".to_owned(),
        ureq::Error::Http(_) | ureq::Error::BadUri(_) => "the URL cannot be sent".to_owned(),
        ureq::Error::Protocol(_) | ureq::Error::LargeResponseHeader(..) => {
            "the response is not valid HTTP/1.1".to_owned()
        }
        _ => "the request failed".to_owned(),
    }
}

/// The certificate name is the server's choice.
fn tls_failed(error: &dyn std::fmt::Display) -> String {
    format!("TLS failed: {}", escape_untrusted(&error.to_string()))
}

/// rustls's error inside an io error names the TLS problem, never the URL.
fn tls_error(error: &io::Error) -> Option<&rustls::Error> {
    error.get_ref()?.downcast_ref::<rustls::Error>()
}

/// A failed read keeps only its kind; ureq timeouts become `TimedOut`.
struct ResponseBody(BodyReader<'static>);

impl Read for ResponseBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .read(buf)
            .map_err(|error| io::Error::from(read_error_kind(error)))
    }
}

fn read_error_kind(error: io::Error) -> io::ErrorKind {
    // Unwraps a ureq error inside the io error.
    match ureq::Error::from(error) {
        ureq::Error::Timeout(_) => io::ErrorKind::TimedOut,
        ureq::Error::Io(error) => error.kind(),
        _ => io::ErrorKind::InvalidData,
    }
}

#[cfg(all(test, debug_assertions))]
mod tests;
