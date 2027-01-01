//! The local CA's contract (D30). The implementation lives in `ck-certs` so this crate stays free
//! of crypto C code (D16) and lints for every target.

use crate::Result;
use crate::paths::Paths;
use crate::site::Site;

/// Runs once per supervisor start; a failure refuses the start rather than serve HTTPS without
/// certificates.
pub trait CertProvider: Send + Sync {
    /// Ensures the CA and a current certificate for every site with `https` on. A bad site
    /// certificate is reissued; a bad CA is an error, never rotated silently.
    fn ensure_certs(&self, paths: &Paths, sites: &[Site]) -> Result<()>;
}

/// For builds without `ck-certs`: issues nothing, so no HTTPS block is rendered.
pub struct NoCerts;

impl CertProvider for NoCerts {
    fn ensure_certs(&self, _paths: &Paths, _sites: &[Site]) -> Result<()> {
        Ok(())
    }
}
