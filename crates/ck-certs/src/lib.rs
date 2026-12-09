//! The local certificate authority and the sites' certificates (round 23,
//! D30).
//!
//! One CA per profile, generated once into `<data>/ca/` and never
//! overwritten; one certificate per site in `<data>/ca/sites/`, issued
//! when missing and reissued when within thirty days of expiry. The CA's
//! profile is the safety rule: path length 0, `serverAuth`-only leaves,
//! and name constraints that permit `.test` alone and exclude every IP
//! range — so even a fully trusted CA can never speak for a real domain or
//! an address, which is what makes installing it into the system store an
//! acceptable thing for a dev tool to do.
//!
//! [`RcgenProvider`] implements ck-core's `CertProvider` and runs once per
//! supervisor start. The issuance code never touches the network, never
//! reads a password, and writes only inside the data folder.
//!
//! The same reader serves the trust helper: [`validate_ca_profile`]
//! accepts exactly this CA's shape, so a local user cannot make root trust
//! anything wider than `.test`.

use std::fs;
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

/// The common name the local CA carries, named in the trust helper's
/// messages and pinned by its profile check.
pub const CA_COMMON_NAME: &str = "CK Dev Local CA";

/// The CA outlives a v1 machine: ten years, leap days included.
const CA_DAYS: i64 = 3653;
/// A site's certificate lives two years, and is reissued while a month
/// remains, so no browser ever meets an expired local certificate.
const SITE_DAYS: i64 = 731;
const REISSUE_WITHIN_DAYS: i64 = 30;
/// Validity starts a day before now, so a machine whose clock is slightly
/// ahead never rejects its own fresh certificate.
const BACKDAYS: i64 = 1;

/// The profile's own CA, issued and written once. A later start finds both
/// files and issues nothing.
pub struct RcgenProvider;

impl CertProvider for RcgenProvider {
    fn ensure_certs(&self, paths: &Paths, sites: &[Site]) -> Result<()> {
        ensure_ca(paths)?;
        for site in sites {
            ensure_site_cert(paths, site)?;
        }
        Ok(())
    }
}

/// The CA's parameters, the one shape [`validate_ca_profile`] accepts.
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
    // The CA may validate `.test` names only, and never an address: the
    // constraint string is RFC 5280's host form ("test" matches `test`
    // and every `something.test`), and the excluded subnets remove the
    // whole IPv4 and IPv6 space, because a permitted-DNS-only list would
    // not restrict SANs of other forms.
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

/// Ensures the CA exists. A certificate without its key is refused, never
/// regenerated: the certificate may already sit in the system trust store,
/// and a trust anchor is not silently rotated. A key without its
/// certificate signs nothing any anchor knows, so that pair is built
/// whole.
fn ensure_ca(paths: &Paths) -> Result<()> {
    let cert_path = paths.ca_cert_file();
    let key_path = paths.ca_key_file();
    if cert_path.exists() && key_path.exists() {
        // The trust anchor is never rotated silently: a CA that cannot be
        // parsed refuses the start, and the fix is the owner's.
        validate_ca_profile(&cert_path)?;
        return Ok(());
    }
    if cert_path.exists() {
        return Err(Error::Internal(format!(
            "{} exists without its key {}; a CA that may already be trusted \
             is never silently regenerated. Restore the key, or remove both \
             files to build a new CA (and trust it again).",
            cert_path.display(),
            key_path.display(),
        )));
    }
    layout::ensure_private_dir(&paths.ca_dir())?;
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| cert_error("generate the CA key", &e))?;
    let params = ca_params()?;
    let certificate = params
        .self_signed(&key)
        .map_err(|e| cert_error("sign the CA", &e))?;
    layout::write_atomic(&cert_path, certificate.pem().as_bytes())?;
    layout::write_atomic(&key_path, key.serialize_pem().as_bytes())?;
    Ok(())
}

/// Ensures one site's certificate is current: the pair exists, the
/// certificate is outside its reissue window, and the key belongs to the
/// certificate — a crash between the pair's two renames can leave a fresh
/// certificate over an old key, which no later start would heal on its
/// own. Anything else is healed by reissuing it, because the CA signs
/// only what the site store spells; a missing CA still refuses the start.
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
    // A leaf only, explicitly: server authentication, never a CA, never
    // anything else. `ExplicitNoCa` writes the `CA: false` basic
    // constraints a v3 leaf should carry.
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

/// Whether the site's pair is current, cross-checked: both files parse,
/// the certificate is outside its reissue window, and the key's public
/// key is the certificate's. A pair that fails any of that is reissued.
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
    // The certificate's public key is its SubjectPublicKeyInfo; rcgen's
    // raw key bytes are the point inside it, the SPKI's very tail.
    certificate.public_key().raw.ends_with(key.public_key_raw())
}

/// The site certificate's expiry as Unix seconds, read from the profile's
/// own file. `None` when the certificate is missing or unreadable: a row
/// without a date is honest, and the next supervisor start issues one.
pub fn site_certificate_expiry(paths: &Paths, slug: &str) -> Option<u64> {
    let pem = fs::read_to_string(paths.site_cert_file(slug)).ok()?;
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).ok()?;
    let certificate = parsed.parse_x509().ok()?;
    Some(certificate.validity().not_after.timestamp() as u64)
}

/// The profile the trust helper accepts: exactly the CA this crate issues.
/// Reads the file once and validates those bytes; the trust install then
/// writes the same bytes, so nothing can change under the path between
/// the check and the write.
pub fn validate_ca_profile(path: &Path) -> Result<()> {
    let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
    validate_ca_bytes(&bytes, path)
}

/// The profile check over bytes already read. `name` is only for
/// messages: this never touches the file system, which is what makes the
/// read-once trust install race-free — a local user who flips a symlink
/// under the `--ca` path after this check still gets exactly the
/// validated bytes installed, nothing else.
///
/// A planted file must carry path length 0, this crate's common name, and
/// name constraints that permit `.test` alone while excluding the whole
/// IPv4 and IPv6 space — a shape that, even trusted, can only ever
/// validate `.test` names, which is why installing it is acceptable.
///
/// The bytes must be exactly one PEM certificate ([`single_pem_block`]):
/// root installs the whole file, and the system bundle takes every block
/// in it, so a second block after a valid first one would be trusted
/// unchecked.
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
        .ok_or_else(|| Error::Internal(format!("{} carries no name constraints", name.display())))?
        .value;
    let permitted = constraints.permitted_subtrees.as_deref().unwrap_or(&[]);
    if permitted.len() != 1
        || !matches!(&permitted[0].base, GeneralName::DNSName(dns) if *dns == "test")
    {
        return Err(Error::Internal(format!(
            "{} does not permit exactly CK Dev's \".test\" subtree",
            name.display()
        )));
    }
    // The exclusions are pinned byte-for-byte to what this crate writes:
    // addr-plus-mask form, all zeros, eight bytes for IPv4 and thirty-two
    // for IPv6 — the whole of both address spaces, and nothing narrower.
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

/// The DER inside `bytes`, which must be exactly one PEM certificate:
/// the BEGIN CERTIFICATE line first, then base64 lines only, then the END
/// CERTIFICATE line, then nothing but ASCII whitespace. The raw bytes are
/// checked here rather than trusted to the PEM reader, which skips text
/// before a block, ends a block at any END line and decodes only the first
/// block; other readers of the system bundle find blocks their own way.
/// Because the body holds no dash, the file holds exactly one BEGIN and
/// one END marker.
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
    let base64_line = |byte: &u8| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'\r' | b'\n')
    };
    if !body.ends_with(b"\n") || !body.iter().all(base64_line) {
        return Err(refuse("its body is not base64 lines"));
    }
    if !after.iter().all(u8::is_ascii_whitespace) {
        return Err(refuse("text follows the END line"));
    }
    let (_, pem) = x509_parser::pem::parse_x509_pem(bytes)
        .map_err(|e| refuse(&format!("its PEM does not decode: {e}")))?;
    if pem.label != "CERTIFICATE" {
        return Err(refuse("its label is not CERTIFICATE"));
    }
    Ok(pem.contents)
}

/// One line for a certificate failure: the operation, then the underlying
/// error, so a start refused here says what could not happen.
fn cert_error(operation: &str, error: &rcgen::Error) -> Error {
    Error::Internal(format!("cannot {operation}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A private folder that removes itself on drop, for the one crate
    /// whose tests cannot use ck-core's test helper (that module is
    /// `#[cfg(test)]` and never leaves ck-core).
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

    /// A profile in a fresh private folder: the provider writes only
    /// inside it, so no test ever touches a real data folder. The data
    /// folder is created the way the supervisor's start creates it, so
    /// the provider finds its parent as it does in production.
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
            front_controller: true,
        }
    }

    #[test]
    fn the_ca_issues_once_and_matches_its_own_profile() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let cert_path = paths.ca_cert_file();
        let key_path = paths.ca_key_file();
        assert!(cert_path.exists() && key_path.exists());
        // The trust helper accepts exactly what the provider wrote.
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

        // The SAN is the site's domain, exactly and only.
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

        // serverAuth only, and never a CA.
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

        // Signed by our CA, with a lifetime near the two-year default.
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
        // The healed file parses and matches its domain again.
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
        // The key is left exactly as it was: no silent rotation happened.
        assert!(paths.ca_key_file().exists());
    }

    #[test]
    fn a_ca_without_its_key_refuses_instead_of_rotating() {
        let (_dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let cert = fs::read(paths.ca_cert_file()).unwrap();
        std::fs::remove_file(paths.ca_key_file()).unwrap();
        let err = RcgenProvider.ensure_certs(&paths, &[]).unwrap_err();
        assert!(
            matches!(err, Error::Internal(ref message) if message.contains("never silently regenerated")),
            "{err:?}"
        );
        // The possibly-trusted certificate is left exactly as it was.
        assert_eq!(fs::read(paths.ca_cert_file()).unwrap(), cert);
    }

    #[test]
    fn a_mismatched_site_pair_is_reissued_whole() {
        let (_dir, paths) = profile();
        let site = one_site(&paths);
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        // The crash window's residue: a fresh certificate over a foreign
        // key (both files exist, both parse, the cert is young).
        let foreign = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        layout::write_atomic(
            &paths.site_key_file(&site.slug),
            foreign.serialize_pem().as_bytes(),
        )
        .unwrap();
        RcgenProvider
            .ensure_certs(&paths, std::slice::from_ref(&site))
            .unwrap();
        // The pair is whole again: the key on disk is the certificate's.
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

        // A self-signed CA without name constraints: the shape an attacker
        // would want trusted, refused.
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

        // And the CA's own leaf: a valid certificate, but not the profile.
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

    /// Root installs the whole file, and the system bundle takes every
    /// block in it, so the check must cover every byte: exactly one
    /// CERTIFICATE block, nothing before it and only whitespace after it.
    #[test]
    fn the_profile_check_accepts_exactly_one_pem_block() {
        let (dir, paths) = profile();
        RcgenProvider.ensure_certs(&paths, &[]).unwrap();
        let own = fs::read(paths.ca_cert_file()).unwrap();
        // The app's own CA, byte for byte as it is written.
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

        // Trailing whitespace alone is still one block.
        let padded = [own, b"\n \r\n".to_vec()].concat();
        validate_ca_bytes(&padded, Path::new("padded.crt")).unwrap();
    }
}
