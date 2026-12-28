//! The verified base of an incremental payload: the served catalog
//! envelope, checked here so that the entries carried from it are signed
//! ones.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ck_core::catalog::envelope;
use ck_core::catalog::schema::{self, Payload};
use ck_core::catalog::trust::Trust;

use crate::{Error, Result, payload, rfc3339};

/// A signed catalog whose payload an incremental build carries forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub sequence: u64,
    pub payload: Payload,
}

/// Reads the envelope file `envelope`, checks its signature with
/// `trust.keys()`, parses its payload as the app does, refuses a field
/// `payload build` never writes, and refuses it once expired at `now`. The
/// CLI passes `Trust::release()`.
///
/// `trust.min_sequence()` is not applied: the floor is for the new payload,
/// which `sign` checks, and an app release sets the floor to the very
/// catalog that becomes the next base.
pub fn load(envelope: &Path, trust: &Trust, now: SystemTime) -> Result<Base> {
    let bytes = fs::read(envelope).map_err(|e| Error::io("read", envelope, e))?;
    let what = |error: &dyn std::fmt::Display| {
        Error::Invalid(format!("the base catalog {}: {error}", envelope.display()))
    };
    let signed = envelope::verify(&bytes, trust.keys()).map_err(|error| what(&error))?;
    let payload = schema::parse(&signed).map_err(|error| what(&error))?;
    payload::check_known_fields(&signed).map_err(|error| what(&error))?;
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    if now >= payload.expires {
        let at = rfc3339(payload.expires).unwrap_or_else(|| payload.expires.to_string());
        return Err(Error::Invalid(format!(
            "the base catalog {} expired at {at}, so it cannot anchor an incremental payload; \
             only a full build can follow it",
            envelope.display()
        )));
    }
    Ok(Base {
        sequence: payload.sequence,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use ck_core::catalog::schema::{
        Arch, ArchiveFormat, Os, Platform, RuntimeName, RuntimeVersion,
    };
    use ck_core::download::policy::TransportPolicy;
    use ck_core::paths::Profile;

    use super::*;
    use crate::key::SecretKey;
    use crate::payload::PayloadSpec;
    use crate::sign::{self, Previous, SignRequest};
    use crate::test_support::TempDir;
    use crate::{DESCRIPTOR_SCHEMA, Descriptor, asset_file_name, release_prefix};

    /// 2100-01-01T00:00:00Z.
    const EXPIRES: u64 = 4_102_444_800;
    const DAY: u64 = 24 * 60 * 60;

    fn new_key() -> SecretKey {
        SecretKey::from_pem(SecretKey::random_pem().as_bytes()).unwrap()
    }

    fn trusting(key: &SecretKey, min_sequence: u64) -> Trust {
        Trust::new(vec![key.verifying_key()], min_sequence).unwrap()
    }

    /// 90 days before [`EXPIRES`], inside `sign`'s lifetime window.
    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(EXPIRES - 90 * DAY)
    }

    /// Signs a payload of one PHP build at `sequence` with `key`, and
    /// returns the envelope's path.
    fn envelope(dir: &Path, sequence: u64, key: &SecretKey) -> PathBuf {
        let name = RuntimeName::new("php").unwrap();
        let version = RuntimeVersion::new("8.5.13-ck3").unwrap();
        let platform = Platform {
            os: Os::Linux,
            arch: Arch::X86_64,
        };
        let descriptor = Descriptor {
            schema: DESCRIPTOR_SCHEMA,
            file: asset_file_name(&name, &version, platform),
            name,
            version,
            license: "PHP-3.01".to_owned(),
            os: platform.os,
            cpu: platform.arch,
            sha256: schema::Sha256Digest::of(b"php"),
            size: 31_457_280,
            format: ArchiveFormat::TarGz,
        };
        let spec = PayloadSpec {
            prefix: release_prefix().unwrap(),
            sequence,
            expires: EXPIRES,
            notes: None,
        };
        let built = payload::assemble(
            &[descriptor],
            &spec,
            &TransportPolicy::current(Profile::Standard),
        )
        .unwrap();
        let payload_path = dir.join(format!("payload-{sequence}.json"));
        payload::write(&built, &payload_path).unwrap();
        let out = dir.join(format!("catalog-{sequence}.json"));
        let request = SignRequest {
            payload: &payload_path,
            out: &out,
            previous: Previous::First,
        };
        sign::sign(&request, key, &trusting(key, 0), now()).unwrap();
        out
    }

    fn refused(result: Result<Base>, reason: &str, case: &str) {
        assert!(
            matches!(&result, Err(Error::Invalid(message)) if message.contains(reason)),
            "{case}: {result:?}"
        );
    }

    #[test]
    fn a_base_loads_only_signed_by_a_trusted_key_and_unexpired() {
        let temp = TempDir::new();
        let key = new_key();
        let path = envelope(&temp.0, 13, &key);
        let base = load(&path, &trusting(&key, 0), now()).unwrap();
        assert_eq!(base.sequence, 13);
        assert_eq!(base.payload.sequence, 13);
        assert_eq!(base.payload.runtimes[0].version.as_str(), "8.5.13-ck3");

        // The floor is the new payload's rule: a base at or below it loads.
        for floor in [13, 14] {
            assert_eq!(load(&path, &trusting(&key, floor), now()).unwrap(), base);
        }

        refused(
            load(&path, &trusting(&new_key(), 0), now()),
            "the base catalog",
            "an untrusted key",
        );

        // One base64 character of the payload changed, so one payload byte.
        let signed = fs::read(&path).unwrap();
        let field = b"\"payload\": \"";
        let at = signed
            .windows(field.len())
            .position(|window| window == field)
            .unwrap()
            + field.len()
            + 10;
        let mut flipped = signed.clone();
        flipped[at] = if flipped[at] == b'A' { b'B' } else { b'A' };
        let flipped_path = temp.0.join("flipped.json");
        fs::write(&flipped_path, flipped).unwrap();
        refused(
            load(&flipped_path, &trusting(&key, 0), now()),
            "the base catalog",
            "a flipped byte",
        );

        refused(
            load(
                &path,
                &trusting(&key, 0),
                UNIX_EPOCH + Duration::from_secs(EXPIRES),
            ),
            "expired at 2100-01-01T00:00:00Z, so it cannot anchor an incremental payload; only \
             a full build can follow it",
            "expired",
        );
    }
}
