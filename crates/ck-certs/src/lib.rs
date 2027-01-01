//! The local CA and site certificates (D30): one CA per profile, never overwritten. It permits
//! only `.test`, which makes system trust acceptable; [`validate_ca_profile`] checks that.

use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, PKCS_ECDSA_P256_SHA256,
};
use time::{Duration, OffsetDateTime};

use ck_core::certs::CertProvider;
use ck_core::error::{Error, Result, escape_untrusted};
use ck_core::layout;
use ck_core::paths::Paths;
use ck_core::site::Site;
use x509_parser::extensions::GeneralName;

/// The CA's common name, shown by the trust helper and pinned by its profile check.
pub const CA_COMMON_NAME: &str = "CK Dev Local CA";

/// Ten years, leap days included.
const CA_DAYS: i64 = 3653;
/// Two years; reissued while a month remains.
const SITE_DAYS: i64 = 731;
const REISSUE_WITHIN_DAYS: i64 = 30;
/// Backdated a day so a slightly fast clock accepts a fresh certificate.
const BACKDAYS: i64 = 1;

/// Issues the profile's CA and site certificates; existing files are kept.
pub struct RcgenProvider;

impl CertProvider for RcgenProvider {
    fn ensure_certs(&self, paths: &Paths, sites: &[Site]) -> Result<()> {
        // The CA stays even with HTTPS off everywhere (D35).
        ensure_ca(paths)?;
        for site in sites.iter().filter(|site| site.https) {
            ensure_site_cert(paths, site)?;
        }
        Ok(())
    }
}

/// The one CA shape [`validate_ca_profile`] accepts.
fn ca_params() -> Result<CertificateParams> {
    let mut params =
        CertificateParams::new(Vec::<String>::new()).map_err(|e| cert_error("build", &e))?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, CA_COMMON_NAME);
    params.distinguished_name = name;
    // Path length 0: this CA signs leaves only, never another CA.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
    ];
    // `.test` names only, and no IP address: a permitted-DNS list alone would not restrict other
    // SAN forms.
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName("test".to_owned())],
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                0,
            )),
            GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(
                IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                0,
            )),
        ],
    });
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(BACKDAYS);
    params.not_after = now + Duration::days(CA_DAYS);
    Ok(params)
}

/// Ensures the CA exists. A certificate without its key is refused, never regenerated: it may
/// already be trusted ([`repair_ca`]). A key alone is rebuilt.
fn ensure_ca(paths: &Paths) -> Result<()> {
    let cert_path = paths.ca_cert_file();
    let key_path = paths.ca_key_file();
    if cert_path.exists() && key_path.exists() {
        // A trusted CA is never rotated silently.
        validate_ca_profile(&cert_path)?;
        return Ok(());
    }
    if ca_key_missing(paths) {
        return Err(Error::Internal(format!(
            "The local CA's key is missing; use Repair HTTPS in Settings ({} exists \
             without {}; a CA that may already be trusted is never silently regenerated)",
            cert_path.display(),
            key_path.display(),
        )));
    }
    layout::ensure_private_dir(&paths.ca_dir())?;
    // Certificates from an earlier CA would still read as current.
    let sites = paths.ca_dir().join("sites");
    match fs::remove_dir_all(&sites) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(Error::io("remove", &sites, e));
        }
        _ => {}
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| cert_error("generate the CA key", &e))?;
    let params = ca_params()?;
    let certificate = params
        .self_signed(&key)
        .map_err(|e| cert_error("sign the CA", &e))?;
    write_ca(
        &key_path,
        &key.serialize_pem(),
        &cert_path,
        &certificate.pem(),
    )
}

/// Key first: a crash leaves a lone key, never a certificate without its key.
fn write_ca(key_path: &Path, key: &str, cert_path: &Path, cert: &str) -> Result<()> {
    layout::write_atomic(key_path, key.as_bytes())?;
    layout::write_atomic(cert_path, cert.as_bytes())
}

/// A CA certificate without its key: no start passes until [`repair_ca`].
pub fn ca_key_missing(paths: &Paths) -> bool {
    paths.ca_cert_file().exists() && !paths.ca_key_file().exists()
}

/// The user's Repair HTTPS: replaces a key-less CA, which must then be trusted again. Never called
/// at start. `true` when it made a CA.
pub fn repair_ca(paths: &Paths) -> Result<bool> {
    if !ca_key_missing(paths) {
        return Ok(false);
    }
    // Removed before the new key exists, so a crash never pairs the two.
    let cert_path = paths.ca_cert_file();
    fs::remove_file(&cert_path).map_err(|e| Error::io("remove", &cert_path, e))?;
    ensure_ca(paths)?;
    Ok(true)
}

/// Reissues a site's certificate unless the pair exists, matches and is not near expiry. A missing
/// CA still refuses the start.
fn ensure_site_cert(paths: &Paths, site: &Site) -> Result<()> {
    if site_cert_current(paths, site) {
        return Ok(());
    }
    let cert_path = paths.site_cert_file(&site.slug);
    let key_path = paths.site_key_file(&site.slug);
    layout::ensure_private_dir(&paths.ca_dir().join("sites"))?;
    let ca_key_pem = fs::read_to_string(paths.ca_key_file())
        .map_err(|e| Error::io("read", paths.ca_key_file(), e))?;
    let ca_cert_pem = fs::read_to_string(paths.ca_cert_file())
        .map_err(|e| Error::io("read", paths.ca_cert_file(), e))?;
    let ca_key = KeyPair::from_pem(&ca_key_pem).map_err(|e| cert_error("load the CA key", &e))?;
    let issuer = Issuer::from_ca_cert_pem(&ca_cert_pem, ca_key)
        .map_err(|e| cert_error("load the CA", &e))?;

    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| cert_error("generate a site key", &e))?;
    let mut params = CertificateParams::new(vec![site.domain()])
        .map_err(|e| cert_error("build a site certificate", &e))?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, site.domain());
    params.distinguished_name = name;
    // A leaf only; `ExplicitNoCa` writes `CA: false`.
    params.is_ca = IsCa::ExplicitNoCa;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(BACKDAYS);
    params.not_after = now + Duration::days(SITE_DAYS);
    let certificate = params
        .signed_by(&key, &issuer)
        .map_err(|e| cert_error("sign a site certificate", &e))?;
    layout::write_atomic(&cert_path, certificate.pem().as_bytes())?;
    layout::write_atomic(&key_path, key.serialize_pem().as_bytes())?;
    Ok(())
}

/// Both files parse, the certificate is not near expiry, and the key matches it.
fn site_cert_current(paths: &Paths, site: &Site) -> bool {
    let Ok(cert_pem) = fs::read_to_string(paths.site_cert_file(&site.slug)) else {
        return false;
    };
    let Ok(key_pem) = fs::read_to_string(paths.site_key_file(&site.slug)) else {
        return false;
    };
    let Ok((_, parsed)) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes()) else {
        return false;
    };
    let Ok(certificate) = parsed.parse_x509() else {
        return false;
    };
    let not_after = certificate.validity().not_after.to_datetime();
    let deadline = OffsetDateTime::now_utc() + Duration::days(REISSUE_WITHIN_DAYS);
    if not_after < deadline {
        return false;
    }
    let Ok(key) = KeyPair::from_pem(&key_pem) else {
        return false;
    };
    // rcgen's raw key bytes are the tail of the certificate's SubjectPublicKeyInfo.
    certificate.public_key().raw.ends_with(key.public_key_raw())
}

/// The site certificate's expiry in Unix seconds, or `None` if missing or unreadable.
pub fn site_certificate_expiry(paths: &Paths, slug: &str) -> Option<u64> {
    let pem = fs::read_to_string(paths.site_cert_file(slug)).ok()?;
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).ok()?;
    let certificate = parsed.parse_x509().ok()?;
    Some(certificate.validity().not_after.timestamp() as u64)
}

/// Checks that `path` holds exactly the CA this crate issues. The bytes read are the bytes
/// installed, so the file cannot be swapped in between.
pub fn validate_ca_profile(path: &Path) -> Result<()> {
    let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    validate_ca_bytes(&bytes, path)
}

/// The profile check over bytes already read; `name` is only for messages. It never touches the
/// file system, so a swapped symlink cannot change what root installs. Accepts only path length 0,
/// our common name and `.test`-only constraints, in exactly one PEM block ([`single_pem_block`]).
pub fn validate_ca_bytes(bytes: &[u8], name: &Path) -> Result<()> {
    let der = single_pem_block(bytes, name)?;
    let (rest, certificate) = x509_parser::parse_x509_certificate(&der)
        .map_err(|e| Error::Internal(format!("{} is not a certificate ({e})", name.display())))?;
    if !rest.is_empty() {
        return Err(Error::Internal(format!(
            "{} carries data after its certificate",
            name.display()
        )));
    }

    let subject = certificate
        .subject()
        .iter_common_name()
        .next()
        .and_then(|common_name| common_name.as_str().ok())
        .unwrap_or_default();
    if subject != CA_COMMON_NAME {
        return Err(Error::Internal(format!(
            "{} is not {} (its subject is \"{}\")",
            name.display(),
            CA_COMMON_NAME,
            escape_untrusted(subject),
        )));
    }
    let basic = certificate
        .basic_constraints()
        .ok()
        .flatten()
        .ok_or_else(|| {
            Error::Internal(format!("{} carries no basic constraints", name.display()))
        })?;
    if !basic.value.ca || basic.value.path_len_constraint != Some(0) {
        return Err(Error::Internal(format!(
            "{} is not a path-length-0 CA",
            name.display()
        )));
    }
    let constraints = certificate
        .name_constraints()
        .ok()
        .flatten()
        .ok_or_else(|| {
            Error::Internal(format!("{} carries no name constraints", name.display()))
        })?;
    // A verifier may skip an extension that is marked non-critical.
    if !constraints.critical {
        return Err(Error::Internal(format!(
            "{} does not mark its name constraints critical",
            name.display()
        )));
    }
    let constraints = constraints.value;
    let permitted = constraints.permitted_subtrees.as_deref().unwrap_or(&[]);
    if permitted.len() != 1
        || !matches!(&permitted[0].base, GeneralName::DNSName(dns) if *dns == "test")
    {
        return Err(Error::Internal(format!(
            "{} does not permit exactly CK Dev's \".test\" subtree",
            name.display()
        )));
    }
    // The exclusions must be byte-for-byte all-zero address+mask, IPv4 and IPv6.
    let excluded = constraints.excluded_subtrees.as_deref().unwrap_or(&[]);
    let whole_v4 = excluded
        .iter()
        .any(|subnet| matches!(&subnet.base, GeneralName::IPAddress(bytes) if bytes.len() == 8 && bytes.iter().all(|byte| *byte == 0)));
    let whole_v6 = excluded
        .iter()
        .any(|subnet| matches!(&subnet.base, GeneralName::IPAddress(bytes) if bytes.len() == 32 && bytes.iter().all(|byte| *byte == 0)));
    if excluded.len() != 2 || !whole_v4 || !whole_v6 {
        return Err(Error::Internal(format!(
            "{} does not exclude the whole IPv4 and IPv6 space",
            name.display()
        )));
    }
    Ok(())
}

const PEM_BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----";
const PEM_END: &[u8] = b"-----END CERTIFICATE-----";

/// The DER of `bytes`, which must be exactly one PEM certificate and trailing whitespace. Checked
/// here, not left to the PEM reader, which skips text and stops at the first block.
fn single_pem_block(bytes: &[u8], name: &Path) -> Result<Vec<u8>> {
    let refuse = |why: &str| {
        Error::Internal(format!(
            "{} is not exactly one PEM certificate ({why})",
            name.display()
        ))
    };
    let rest = bytes
        .strip_prefix(PEM_BEGIN)
        .ok_or_else(|| refuse("it must start with the BEGIN CERTIFICATE line"))?;
    let body_and_end = rest
        .strip_prefix(b"\r\n")
        .or_else(|| rest.strip_prefix(b"\n"))
        .ok_or_else(|| refuse("the BEGIN line carries more text"))?;
    let end = body_and_end
        .windows(PEM_END.len())
        .position(|window| window == PEM_END)
        .ok_or_else(|| refuse("it has no END CERTIFICATE line"))?;
    let (body, after) = body_and_end.split_at(end);
    let after = &after[PEM_END.len()..];
    let der = strict_base64(body).ok_or_else(|| refuse("its body is not strict base64 lines"))?;
    if !after.iter().all(u8::is_ascii_whitespace) {
        return Err(refuse("text follows the END line"));
    }
    let (_, pem) = x509_parser::pem::parse_x509_pem(bytes)
        .map_err(|e| refuse(&format!("its PEM does not decode: {e}")))?;
    if pem.label != "CERTIFICATE" {
        return Err(refuse("its label is not CERTIFICATE"));
    }
    if pem.contents != der {
        return Err(refuse("its body decodes two ways"));
    }
    Ok(pem.contents)
}

/// Characters on one full PEM body line.
const PEM_LINE: usize = 64;

/// Decodes a PEM body in its one canonical form, or `None`.
fn strict_base64(body: &[u8]) -> Option<Vec<u8>> {
    let mut lines: Vec<&[u8]> = body.split(|byte| *byte == b'\n').collect();
    // The body ends with a line terminator, so the last piece is empty.
    if lines.pop() != Some(&[][..]) || lines.is_empty() {
        return None;
    }
    let last = lines.len() - 1;
    let mut text = Vec::with_capacity(lines.len() * PEM_LINE);
    for (index, line) in lines.iter().enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let fits = if index == last {
            (1..=PEM_LINE).contains(&line.len())
        } else {
            line.len() == PEM_LINE
        };
        if !fits {
            return None;
        }
        text.extend_from_slice(line);
    }
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let padding = text.iter().rev().take_while(|byte| **byte == b'=').count();
    if padding > 2 {
        return None;
    }
    let data = &text[..text.len() - padding];
    let mut values = Vec::with_capacity(data.len());
    for byte in data {
        values.push(base64_value(*byte)?);
    }
    let mut der = Vec::with_capacity(values.len() * 3 / 4);
    for group in values.chunks(4) {
        let bits = group
            .iter()
            .fold(0u32, |acc, value| (acc << 6) | u32::from(*value))
            << (6 * (4 - group.len()));
        let bytes = bits.to_be_bytes();
        match group.len() {
            4 => der.extend_from_slice(&bytes[1..4]),
            // Unused bits must be zero, so one DER has one encoding.
            3 if bytes[3] == 0 => der.extend_from_slice(&bytes[1..3]),
            2 if bytes[2] == 0 && bytes[3] == 0 => der.push(bytes[1]),
            _ => return None,
        }
    }
    Some(der)
}

/// The value of one base64 character; `None` otherwise, `=` included.
fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// One error line: the operation and the cause.
fn cert_error(operation: &str, error: &rcgen::Error) -> Error {
    Error::Internal(format!("cannot {operation}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A self-removing temp folder; ck-core's test helper is not visible here.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("ck-cert-{tag}-{}-{nanos}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A profile in a private temp folder, so no test touches real data.
    fn profile() -> (TempDir, Paths) {
        let dir = TempDir::new("certs");
        let paths = Paths {
            home: dir.path().join("home"),
            data: dir.path().join("data"),
            profile: ck_core::paths::Profile::Standard,
        };
        ck_core::layout::ensure_private_dir(&paths.data).unwrap();
        (dir, paths)
    }

    fn one_site(paths: &Paths) -> Site {
        Site {
            slug: "myapp".to_owned(),
            root: paths.home.join("projects").join("myapp"),
            php_line: "8.5".to_owned(),
            rewrite: ck_core::site::Rewrite::FrontController,
            web_dir: String::new(),
            https: true,
            node: None,
            startup: None,
        }
    }

    #[test]
    fn the_ca_issues_once_and_matches_its_own_profile() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let cert_path = paths.ca_cert_file();
        let key_path = paths.ca_key_file();
        assert!(cert_path.exists() && key_path.exists());
        validate_ca_profile(&cert_path).unwrap();
    }

    #[test]
    fn a_second_ensure_issues_nothing_new() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let cert = fs::read(paths.ca_cert_file()).unwrap();
        let key = fs::read(paths.ca_key_file()).unwrap();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        assert_eq!(fs::read(paths.ca_cert_file()).unwrap(), cert);
        assert_eq!(fs::read(paths.ca_key_file()).unwrap(), key);
    }

    #[test]
    fn a_site_certificate_matches_its_domain_and_serves_only() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        let pem = fs::read_to_string(paths.site_cert_file(&site.slug)).unwrap();
        let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = parsed.parse_x509().unwrap();

        let sans: Vec<_> = cert
            .subject_alternative_name()
            .ok()
            .flatten()
            .expect("the certificate carries a SAN extension")
            .value
            .general_names
            .iter()
            .map(|name| name.to_string())
            .collect();
        assert_eq!(sans, ["DNSName(myapp.test)"]);

        let eku = cert
            .extended_key_usage()
            .ok()
            .flatten()
            .expect("an EKU extension");
        assert_eq!(eku.value.other.len(), 0);
        assert!(eku.value.server_auth);
        assert!(!eku.value.client_auth);
        let basic = cert
            .basic_constraints()
            .ok()
            .flatten()
            .expect("basic constraints");
        assert!(!basic.value.ca);

        // Signed by our CA, with a two-year lifetime.
        let issuer = cert
            .issuer()
            .iter_common_name()
            .next()
            .and_then(|common_name| common_name.as_str().ok())
            .unwrap_or_default();
        assert_eq!(issuer, CA_COMMON_NAME);
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let not_after = cert.validity().not_after.timestamp();
        let year = 365 * 86_400;
        assert!(not_after - now > year, "the certificate lives over a year");
        assert!(not_after - now < 3 * year, "but under three");
    }

    #[test]
    fn a_site_with_https_off_gets_no_certificate() {
        let (_dir, paths) = profile();
        let site = Site {
            https: false,
            ..one_site(&paths)
        };
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        assert!(paths.ca_cert_file().exists());
        assert!(!paths.site_cert_file(&site.slug).exists());
        assert!(!paths.site_key_file(&site.slug).exists());
    }

    #[test]
    fn a_corrupt_site_certificate_is_healed_by_reissue() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        fs::write(paths.site_cert_file(&site.slug), b"not a certificate").unwrap();
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        let pem = fs::read_to_string(paths.site_cert_file(&site.slug)).unwrap();
        let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        let cert = parsed.parse_x509().unwrap();
        let san = cert
            .subject_alternative_name()
            .ok()
            .flatten()
            .expect("a SAN extension")
            .value
            .general_names
            .first()
            .expect("one SAN");
        assert_eq!(san.to_string(), "DNSName(myapp.test)");
    }

    #[test]
    fn a_corrupt_ca_refuses_the_start_instead_of_rotating() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        fs::write(paths.ca_cert_file(), b"not a certificate").unwrap();
        let err = RcgenProvider.ensure_certs(&paths, &[]).unwrap_err();
        assert!(
            matches!(err, Error::Internal(ref message) if message.contains("not exactly one PEM certificate")),
            "{err:?}"
        );
        assert!(paths.ca_key_file().exists());
    }

    #[test]
    fn a_ca_without_its_key_refuses_instead_of_rotating() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        assert!(!ca_key_missing(&paths));
        let cert = fs::read(paths.ca_cert_file()).unwrap();
        std::fs::remove_file(paths.ca_key_file()).unwrap();
        let err = RcgenProvider.ensure_certs(&paths, &[]).unwrap_err();
        assert!(
            matches!(err, Error::Internal(ref message)
                if message.contains("use Repair HTTPS")
                    && message.contains("never silently regenerated")),
            "{err:?}"
        );
        assert_eq!(fs::read(paths.ca_cert_file()).unwrap(), cert);
        assert!(ca_key_missing(&paths));
    }

    #[test]
    fn repair_makes_a_new_ca_only_when_the_key_is_gone() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        let cert = fs::read(paths.ca_cert_file()).unwrap();
        assert!(!repair_ca(&paths).unwrap());
        assert_eq!(fs::read(paths.ca_cert_file()).unwrap(), cert);

        std::fs::remove_file(paths.ca_key_file()).unwrap();
        assert!(repair_ca(&paths).unwrap());
        assert_ne!(fs::read(paths.ca_cert_file()).unwrap(), cert);
        assert!(paths.ca_key_file().exists());
        validate_ca_profile(&paths.ca_cert_file()).unwrap();
        assert!(!paths.site_cert_file(&site.slug).exists());
    }

    #[test]
    fn the_ca_key_is_written_before_its_certificate() {
        let (dir, _paths) = profile();
        let key = dir.path().join("ca.key");
        let cert = dir.path().join("missing").join("ca.crt");
        assert!(write_ca(&key, "key", &cert, "cert").is_err());
        assert!(key.exists());
    }

    #[test]
    fn a_mismatched_site_pair_is_reissued_whole() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        // The crash window: a fresh certificate over a foreign key.
        let foreign = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        layout::write_atomic(
            &paths.site_key_file(&site.slug),
            foreign.serialize_pem().as_bytes(),
        )
        .unwrap();
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        let cert_pem = fs::read_to_string(paths.site_cert_file(&site.slug)).unwrap();
        let key_pem = fs::read_to_string(paths.site_key_file(&site.slug)).unwrap();
        let (_, parsed) = x509_parser::pem::parse_x509_pem(cert_pem.as_bytes()).unwrap();
        let cert = parsed.parse_x509().unwrap();
        let key = KeyPair::from_pem(&key_pem).unwrap();
        assert!(cert.public_key().raw.ends_with(key.public_key_raw()));
    }

    #[test]
    fn the_profile_check_refuses_a_foreign_ca() {
        let (dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();

        // A self-signed CA without name constraints is refused.
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "CK Dev Local CA");
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let planted = params.self_signed(&key).unwrap();
        let planted_path = dir.path().join("planted-ca.crt");
        fs::write(&planted_path, planted.pem().as_bytes()).unwrap();
        let err = validate_ca_profile(&planted_path).unwrap_err();
        assert!(
            matches!(err, Error::Internal(ref message) if message.contains("name constraints")),
            "{err:?}"
        );

        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        let err = validate_ca_profile(&paths.site_cert_file(&site.slug)).unwrap_err();
        assert!(
            matches!(err, Error::Internal(ref message) if message.contains("not CK Dev Local CA")),
            "{err:?}"
        );
    }

    /// Root installs the whole file, so every byte is checked.
    #[test]
    fn the_profile_check_accepts_exactly_one_pem_block() {
        let (dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let own = fs::read(paths.ca_cert_file()).unwrap();
        validate_ca_bytes(&own, &paths.ca_cert_file()).unwrap();

        // A second, unconstrained CA to smuggle in.
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let foreign = params.self_signed(&key).unwrap().pem().into_bytes();
        let own_text = String::from_utf8(own.clone()).unwrap();
        let end = "-----END CERTIFICATE-----";

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("two blocks", [own.clone(), foreign.clone()].concat()),
            (
                "two blocks, ours second",
                [foreign.clone(), own.clone()].concat(),
            ),
            ("leading text", [b"note\n".to_vec(), own.clone()].concat()),
            ("leading blank line", [b"\n".to_vec(), own.clone()].concat()),
            (
                "trailing garbage",
                [own.clone(), b"garbage\n".to_vec()].concat(),
            ),
            (
                "junk on the END line",
                own_text
                    .replacen(end, &format!("{end}junk"), 1)
                    .into_bytes(),
            ),
            (
                "a mismatched END label",
                own_text
                    .replacen(end, "-----END PRIVATE KEY-----", 1)
                    .into_bytes(),
            ),
            (
                "text on the BEGIN line",
                own_text
                    .replacen(
                        "-----BEGIN CERTIFICATE-----",
                        "-----BEGIN CERTIFICATE-----x",
                        1,
                    )
                    .into_bytes(),
            ),
        ];
        for (what, bytes) in cases {
            let planted = dir.path().join("planted.crt");
            fs::write(&planted, &bytes).unwrap();
            assert!(
                validate_ca_profile(&planted).is_err(),
                "{what} must be refused"
            );
        }

        let padded = [own.clone(), b"\n \r\n".to_vec()].concat();
        validate_ca_bytes(&padded, Path::new("padded.crt")).unwrap();

        // rcgen writes CRLF on Windows.
        let lf = own_text.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        validate_ca_bytes(lf.as_bytes(), Path::new("lf.crt")).unwrap();
        validate_ca_bytes(crlf.as_bytes(), Path::new("crlf.crt")).unwrap();

        // Refused by the body rule even though a lenient reader would decode them.
        let mut lines: Vec<&str> = own_text.lines().collect();
        let body: String = lines[1..lines.len() - 1].concat();
        let rewrapped = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n{end}\n",
            body.as_bytes()
                .chunks(76)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
        );
        lines.insert(2, "");
        let blank = format!("{}\n", lines.join("\n"));
        for (what, text) in [("a blank line", blank), ("76-character lines", rewrapped)] {
            let err = single_pem_block(text.as_bytes(), Path::new("planted.crt")).unwrap_err();
            assert!(
                matches!(err, Error::Internal(ref message) if message.contains("strict base64")),
                "{what} must be refused by the body rule: {err:?}"
            );
        }
    }

    #[test]
    fn a_pem_body_decodes_only_in_its_canonical_form() {
        let full = "QUJD".repeat(16);
        assert_eq!(strict_base64(b"QUJD\n").unwrap(), b"ABC");
        assert_eq!(strict_base64(b"QUI=\r\n").unwrap(), b"AB");
        assert_eq!(strict_base64(b"QQ==\n").unwrap(), b"A");
        assert_eq!(
            strict_base64(format!("{full}\nQQ==\n").as_bytes())
                .unwrap()
                .len(),
            49
        );
        // A full last line is still a last line of 1 to 64 characters.
        assert_eq!(
            strict_base64(format!("{full}\n").as_bytes()).unwrap().len(),
            48
        );
        for refused in [
            "QQ==QUJD\n".to_owned(),     // padding inside the body
            "QUJD\nQQ==\n".to_owned(),   // a short line before the last
            "QUJD\n\n".to_owned(),       // a blank last line
            format!("{full}\n\nQUJD\n"), // a blank line inside
            "QR==\n".to_owned(),         // unused bits set
            "QUJ\n".to_owned(),          // not a whole group
            "Q===\n".to_owned(),         // three padding characters
            "QUJD".to_owned(),           // no line terminator
            "QU JD\n".to_owned(),        // a space
            "QU\rJD\n".to_owned(),       // a carriage return inside a line
            format!("{full}QUJD\n"),     // a line of 68 characters
            "\n".to_owned(),             // no data at all
        ] {
            assert_eq!(strict_base64(refused.as_bytes()), None, "{refused:?}");
        }
    }
}
