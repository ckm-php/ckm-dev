//! The local certificate authority's contract (round 23, D30).
//!
//! ck-core holds only the contract: the trait the supervisor's start calls
//! once, before any config is rendered, so the HTTPS server blocks always
//! name certificate files that exist. The implementation — `rcgen` over
//! `ring` — lives in the `ck-certs` crate, which joins `ck-net` as the only
//! crates that link TLS (D16's note, D30), so this crate stays free of
//! crypto-C and lints for every target.

use crate::Result;
use crate::paths::Paths;
use crate::site::Site;

/// Issues the local CA and the certificates of the sites that serve HTTPS.
///
/// The provider runs once per supervisor start, on the start path only:
/// never on a client command, never in the background. A failure refuses
/// the start (fail closed) — a supervisor that serves HTTPS blocks naming
/// missing files is worse than no supervisor.
pub trait CertProvider: Send + Sync {
    /// Ensures `<data>/ca/` holds the CA, and every site in `sites` with
    /// `https` on holds a current certificate in `<data>/ca/sites/` (a site
    /// with `https` off is skipped), issuing what is missing
    /// and reissuing what is within thirty days of expiry. A corrupt site
    /// certificate is healed by reissuing it; a corrupt CA is an error,
    /// because a trust anchor must never rotate silently.
    fn ensure_certs(&self, paths: &Paths, sites: &[Site]) -> Result<()>;
}

/// The provider of a build without `ck-certs` (a cross-target lint build):
/// issues nothing, and because no certificate exists, the config renders
/// no HTTPS block. The next provider-bearing start issues both halves.
pub struct NoCerts;

impl CertProvider for NoCerts {
    fn ensure_certs(&self, _paths: &Paths, _sites: &[Site]) -> Result<()> {
        Ok(())
    }
}
