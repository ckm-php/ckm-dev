//! Signs a payload into a format-1 envelope (`ck_core::catalog::envelope`),
//! and verifies an envelope (D25).
//!
//! The CLI passes `Trust::release()`, the keys compiled into `ck-core`, and
//! the current time. Tests pass a trust of throwaway keys.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ck_core::catalog::envelope::{self, FORMAT};
use ck_core::catalog::schema::{self, Payload};
use ck_core::catalog::trust::{SIGNING_CONTEXT, Trust, key_id};
use ck_core::download::policy::TransportPolicy;
use ck_core::paths::Profile;
use serde::{Deserialize, Serialize};

use crate::key::SecretKey;
use crate::{Error, Result, lock, payload, release_prefix, rfc3339, to_pretty_json, version};

/// The shortest lifetime `sign` accepts: the payload must expire at least
/// this long after now.
pub const MIN_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The longest lifetime `sign` accepts. A catalog lives 90 days and is
/// re-signed at least every 60.
pub const MAX_LIFETIME: Duration = Duration::from_secs(100 * 24 * 60 * 60);

/// What the new sequence must be higher than.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Previous<'a> {
    /// `--first`: no catalog was published before, and the output must not
    /// exist yet.
    First,
    /// `--previous <envelope>`: the last published envelope. Its signature
    /// must verify under the trust, and the new sequence must be higher.
    Envelope(&'a Path),
}

/// The files `sign` reads and writes.
#[derive(Debug, Clone, Copy)]
pub struct SignRequest<'a> {
    /// The payload file, in the canonical form `payload build` writes.
    pub payload: &'a Path,
    /// Where the envelope goes. It may be the `--previous` file.
    pub out: &'a Path,
    pub previous: Previous<'a>,
}

/// What `sign` and `verify` print about an envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub key_id: String,
    pub sequence: u64,
    /// Unix seconds.
    pub expires: u64,
    /// Entries in `runtimes`.
    pub runtimes: usize,
    /// Artifacts in all runtimes.
    pub artifacts: usize,
}

impl Summary {
    /// The summary of `payload`, signed by the key with id `key_id`.
    pub fn new(key_id: String, payload: &Payload) -> Self {
        Self {
            key_id,
            sequence: payload.sequence,
            expires: payload.expires,
            runtimes: payload.runtimes.len(),
            artifacts: payload
                .runtimes
                .iter()
                .map(|runtime| runtime.artifacts.len())
                .sum(),
        }
    }

    /// `key<TAB>value` lines, in this order, with `expires` in RFC 3339:
    ///
    /// ```text
    /// key_id     <16 hex>
    /// sequence   <n>
    /// expires    2027-02-17T00:00:00Z
    /// runtimes   <n>
    /// artifacts  <n>
    /// ```
    pub fn render(&self) -> Result<String> {
        let expires = rfc3339(self.expires).ok_or_else(|| {
            Error::Invalid(format!("the expiry {} is out of range", self.expires))
        })?;
        Ok(format!(
            "key_id\t{}\nsequence\t{}\nexpires\t{expires}\nruntimes\t{}\nartifacts\t{}\n",
            self.key_id, self.sequence, self.runtimes, self.artifacts
        ))
    }
}

/// Signs the payload into an envelope at `request.out`, and returns its
/// summary. In order, and nothing is written unless every step passes:
///
/// 1. The payload: read with `payload::read` (canonical form, and no field
///    `payload build` never writes, though the app would ignore one), every URL
///    exactly where `payload::check_urls` puts it under
///    `crate::release_prefix()` with the release transport policy (an `app`
///    entry's deb only on the app's own `v<X.Y.Z>` release there), and its
///    expiry between [`MIN_LIFETIME`] and [`MAX_LIFETIME`] after `now`.
/// 2. The sequence: at least `trust.min_sequence()`, the floor the app
///    refuses below. With [`Previous::Envelope`], that envelope must verify
///    under `trust` and the new sequence must be higher than its sequence;
///    with [`Previous::First`], `request.out` must not exist.
/// 3. The versions: every runtime version is one the app can order, the
///    first dated build waits for an app entry that reads it, the first
///    Node or PostgreSQL runtime for an app entry that runs it, and the app
///    entry is not older than the previous one (`version::check_orderable`,
///    `version::check_dated_guard`, `version::check_new_runtimes_guard` and
///    `version::check_app_forward` against the previous envelope's payload;
///    with [`Previous::First`] there is none).
/// 4. The signature: `key` signs `SIGNING_CONTEXT` followed by the payload
///    bytes, into envelope format 1.
/// 5. The self-check: the envelope must pass
///    `ck_core::catalog::envelope::verify` with `trust.keys()` and give back
///    the same payload bytes. A key that `trust` does not hold fails here.
/// 6. The envelope is written atomically.
///
/// It runs anywhere; the CLI adds the CI and platform refusals before it
/// reads the key.
pub fn sign(
    request: &SignRequest<'_>,
    key: &SecretKey,
    trust: &Trust,
    now: SystemTime,
) -> Result<Summary> {
    let (bytes, payload) = payload::read(request.payload)?;
    payload::check_urls(
        &payload,
        release_prefix()?,
        &TransportPolicy::current(Profile::Standard),
    )?;
    check_lifetime(payload.expires, now)?;
    // The app refuses a sequence below the floor it was built with.
    if payload.sequence < trust.min_sequence() {
        return Err(Error::Invalid(format!(
            "the payload's sequence {} is below {}, the compiled MIN_SEQUENCE, so the app \
             would refuse it as outdated",
            payload.sequence,
            trust.min_sequence()
        )));
    }

    let previous = match request.previous {
        Previous::First => match fs::symlink_metadata(request.out) {
            Ok(_) => {
                return Err(Error::Invalid(format!(
                    "{} already exists: `--first` only writes a new file; pass the last \
                     published envelope with `--previous`",
                    request.out.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("inspect", request.out, e)),
        },
        Previous::Envelope(path) => {
            // Only the signature and the sequence: an expired previous
            // catalog can still be followed by a new one.
            let previous = fs::read(path).map_err(|e| Error::io("read", path, e))?;
            let previous = envelope::verify(&previous, trust.keys())
                .and_then(|bytes| schema::parse(&bytes))
                .map_err(|error| {
                    Error::Invalid(format!("the previous envelope {}: {error}", path.display()))
                })?;
            if payload.sequence <= previous.sequence {
                return Err(Error::Invalid(format!(
                    "the payload's sequence {} must be higher than {}, the previous envelope's",
                    payload.sequence, previous.sequence
                )));
            }
            Some(previous)
        }
    };
    version::check_orderable(&payload)?;
    version::check_dated_guard(&payload, previous.as_ref())?;
    version::check_new_runtimes_guard(&payload, previous.as_ref())?;
    version::check_app_forward(&payload, previous.as_ref())?;

    let public = key.verifying_key();
    let id = key_id(&public);
    let signature = key.sign(&[SIGNING_CONTEXT, bytes.as_slice()].concat())?;
    let signed = to_pretty_json(&EnvelopeOut {
        format: FORMAT,
        key_id: &id,
        payload: STANDARD.encode(&bytes),
        signature: STANDARD.encode(signature.to_bytes()),
    })?;

    // The self-check: the app's own envelope check, with the same keys.
    if !trust.keys().contains(&public) {
        return Err(Error::Invalid(format!(
            "key {id} is not a compiled release key, so the app would refuse this \
             envelope; nothing was written"
        )));
    }
    let checked = envelope::verify(&signed, trust.keys()).map_err(|error| {
        Error::Invalid(format!(
            "the new envelope fails its self-check, so nothing was written: {error}"
        ))
    })?;
    if checked != bytes {
        return Err(Error::Invalid(
            "the new envelope reads back other payload bytes, so nothing was written".to_owned(),
        ));
    }

    lock::write_atomic(request.out, &signed)?;
    Ok(Summary::new(id, &payload))
}

/// Checks the envelope file `envelope` with `trust`: its signature, then its
/// payload with `ck_core::catalog::schema::parse`, and refuses one that is
/// expired at `now`, as the app does. Unlike the app, it also refuses a
/// payload field `payload build` never writes
/// (`payload::check_known_fields`). With `payload`, the signed bytes must
/// equal that file's bytes exactly. Returns its summary.
pub fn verify(
    envelope: &Path,
    payload: Option<&Path>,
    trust: &Trust,
    now: SystemTime,
) -> Result<Summary> {
    let bytes = fs::read(envelope).map_err(|e| Error::io("read", envelope, e))?;
    let signed = envelope::verify(&bytes, trust.keys())?;
    let parsed = schema::parse(&signed)?;
    payload::check_known_fields(&signed)?;
    // The app's rule: a catalog is refused at or after its expiry.
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    if now >= parsed.expires {
        return Err(Error::Core(ck_core::Error::CatalogExpired {
            expires: parsed.expires,
        }));
    }
    if let Some(path) = payload {
        let expected = fs::read(path).map_err(|e| Error::io("read", path, e))?;
        if expected != signed {
            return Err(Error::Invalid(format!(
                "{} is not the payload {} signs, byte for byte",
                path.display(),
                envelope.display()
            )));
        }
    }
    // The signature passed, so the id names the trusted key that made it.
    let EnvelopeKeyId { key_id: id } = serde_json::from_slice(&bytes)
        .map_err(|_| Error::Invalid(format!("{} has no readable key id", envelope.display())))?;
    Ok(Summary::new(id, &parsed))
}

/// Envelope format 1 as `sign` writes it, in the field order
/// `ck_core::catalog::envelope` documents.
#[derive(Serialize)]
struct EnvelopeOut<'a> {
    format: u32,
    key_id: &'a str,
    /// Standard base64 with padding.
    payload: String,
    /// Standard base64 with padding.
    signature: String,
}

/// The one field `verify` reads itself, after `envelope::verify` passed.
#[derive(Deserialize)]
struct EnvelopeKeyId {
    key_id: String,
}

/// [`MIN_LIFETIME`] <= `expires` - `now` <= [`MAX_LIFETIME`].
fn check_lifetime(expires: u64, now: SystemTime) -> Result<()> {
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Invalid("the clock reads before 1970".to_owned()))?
        .as_secs();
    let earliest = now.saturating_add(MIN_LIFETIME.as_secs());
    let latest = now.saturating_add(MAX_LIFETIME.as_secs());
    if (earliest..=latest).contains(&expires) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "the payload expires at {expires} (Unix time); `sign` accepts {} to {} days \
             from now ({now})",
            MIN_LIFETIME.as_secs() / DAY,
            MAX_LIFETIME.as_secs() / DAY
        )))
    }
}

/// Seconds in a day.
const DAY: u64 = 24 * 60 * 60;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ck_core::catalog::schema::{
        Arch, ArchiveFormat, Artifact, Os, Platform, Runtime, RuntimeName, RuntimeVersion, SCHEMA,
        Sha256Digest,
    };
    use ck_core::catalog::{self, Catalog};
    use ck_core::layout;
    use ck_core::paths::Paths;

    use super::*;
    use crate::payload::{AppRelease, PayloadSpec};
    use crate::test_support::TempDir;
    use crate::{APP_PLATFORM, DESCRIPTOR_SCHEMA, Descriptor, asset_file_name};

    /// 2100-01-01T00:00:00Z: far enough ahead for `payload::assemble`, which
    /// reads the real clock. Each test picks `now` relative to it.
    const EXPIRES: u64 = 4_102_444_800;

    /// `days` before [`EXPIRES`].
    fn days_before_expiry(days: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(EXPIRES - days * DAY)
    }

    /// A throwaway key, read the way `load` reads one.
    fn new_key() -> SecretKey {
        SecretKey::from_pem(SecretKey::random_pem().as_bytes()).unwrap()
    }

    fn trusting(key: &SecretKey) -> Trust {
        Trust::new(vec![key.verifying_key()], 0).unwrap()
    }

    /// Writes the canonical payload of one PHP build, with its URL under
    /// `prefix`, to `dir/payload-<sequence>.json`.
    fn write_payload(dir: &Path, sequence: u64, prefix: &str) -> PathBuf {
        write_payload_with_notes(dir, sequence, prefix, None)
    }

    /// [`write_payload`], reading notes from `notes`.
    fn write_payload_with_notes(
        dir: &Path,
        sequence: u64,
        prefix: &str,
        notes: Option<&Path>,
    ) -> PathBuf {
        write_built(dir, sequence, prefix, notes, None)
    }

    /// [`write_payload`] with the app entry of release 0.3.0, its URL under
    /// `prefix`, and its notes in `dir/app-notes`.
    fn write_payload_with_app(dir: &Path, sequence: u64, prefix: &str) -> PathBuf {
        let notes = dir.join("app-notes");
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("ck-dev-0.3.0.txt"), format!("{APP_NOTE}\n")).unwrap();
        let app = AppRelease {
            version: "0.3.0".to_owned(),
            platform: APP_PLATFORM,
            sha256: Sha256Digest::of(b"deb"),
            size: 11_450_168,
        };
        write_built(dir, sequence, prefix, Some(&notes), Some(&app))
    }

    const APP_NOTE: &str = "Updates from inside the app.";

    fn write_built(
        dir: &Path,
        sequence: u64,
        prefix: &str,
        notes: Option<&Path>,
        app: Option<&AppRelease>,
    ) -> PathBuf {
        let name = RuntimeName::new("php").unwrap();
        let version = RuntimeVersion::new("8.5.12-ck1").unwrap();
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
            sha256: Sha256Digest::of(b"php"),
            size: 31_457_280,
            format: ArchiveFormat::TarGz,
        };
        let spec = PayloadSpec {
            prefix,
            sequence,
            expires: EXPIRES,
            notes,
        };
        let built = payload::assemble_with_app(
            &[descriptor],
            app,
            &spec,
            &TransportPolicy::current(Profile::Standard),
        )
        .unwrap();
        let path = dir.join(format!("payload-{sequence}.json"));
        payload::write(&built, &path).unwrap();
        path
    }

    fn accept(
        root: &TempDir,
        trust: &Trust,
        bytes: &[u8],
        now: SystemTime,
    ) -> ck_core::Result<Catalog> {
        let paths = Paths {
            home: root.0.clone(),
            data: root.0.join("data"),
            profile: Profile::Isolated,
        };
        layout::ensure(&paths).unwrap();
        catalog::accept(&paths, trust, bytes, now)
    }

    // T1
    #[test]
    fn a_signed_envelope_is_accepted_by_the_app_and_refused_after_one_flipped_byte() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let payload = write_payload(&temp.0, 1, release_prefix().unwrap());
        let out = temp.0.join("catalog-v1.json");
        let request = SignRequest {
            payload: &payload,
            out: &out,
            previous: Previous::First,
        };
        let summary = sign(&request, &key, &trust, now).unwrap();
        assert_eq!(
            summary,
            Summary {
                key_id: key_id(&key.verifying_key()),
                sequence: 1,
                expires: EXPIRES,
                runtimes: 1,
                artifacts: 1,
            }
        );
        assert_eq!(
            verify(&out, Some(payload.as_path()), &trust, now).unwrap(),
            summary
        );

        let signed = fs::read(&out).unwrap();
        let profile = TempDir::new();
        assert_eq!(
            accept(&profile, &trust, &signed, now).unwrap().sequence(),
            1
        );

        // One base64 character of the payload changed, so one payload byte.
        let field = b"\"payload\": \"";
        let at = signed
            .windows(field.len())
            .position(|window| window == field)
            .unwrap()
            + field.len()
            + 10;
        let mut flipped = signed.clone();
        flipped[at] = if flipped[at] == b'A' { b'B' } else { b'A' };
        let result = accept(&TempDir::new(), &trust, &flipped, now);
        assert!(
            matches!(result, Err(ck_core::Error::CatalogUntrusted { .. })),
            "{result:?}"
        );

        let other = write_payload(&temp.0, 2, release_prefix().unwrap());
        let error = verify(&out, Some(other.as_path()), &trust, now).unwrap_err();
        assert!(error.to_string().contains("byte for byte"), "{error}");
        let expired = verify(&out, None, &trust, days_before_expiry(0));
        assert!(
            matches!(
                expired,
                Err(Error::Core(ck_core::Error::CatalogExpired { .. }))
            ),
            "{expired:?}"
        );
    }

    // T1
    #[test]
    fn a_key_the_trust_does_not_hold_writes_nothing() {
        let temp = TempDir::new();
        let key = new_key();
        let payload = write_payload(&temp.0, 1, release_prefix().unwrap());
        let out = temp.0.join("catalog-v1.json");
        let request = SignRequest {
            payload: &payload,
            out: &out,
            previous: Previous::First,
        };
        let error = sign(
            &request,
            &key,
            &trusting(&new_key()),
            days_before_expiry(90),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not a compiled release key"), "{error}");
        assert!(fs::symlink_metadata(&out).is_err());
    }

    // T2
    #[test]
    fn sign_refuses_a_bad_sequence_lifetime_or_payload_and_writes_nothing() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let prefix = release_prefix().unwrap();
        let out = temp.0.join("catalog-v1.json");
        let first = SignRequest {
            payload: &write_payload(&temp.0, 2, prefix),
            out: &out,
            previous: Previous::First,
        };
        sign(&first, &key, &trust, now).unwrap();
        let published = fs::read(&out).unwrap();

        // An envelope by a key the trust does not hold.
        let stranger = new_key();
        let foreign = temp.0.join("foreign.json");
        let request = SignRequest {
            payload: &write_payload(&temp.0, 3, prefix),
            out: &foreign,
            previous: Previous::First,
        };
        sign(&request, &stranger, &trusting(&stranger), now).unwrap();

        let outside_dir = temp.0.join("outside");
        fs::create_dir(&outside_dir).unwrap();
        let outside = write_payload(
            &outside_dir,
            3,
            "https://github.com/someone/else/releases/download/",
        );
        let compact = temp.0.join("compact.json");
        let (_, parsed) = payload::read(&write_payload(&temp.0, 3, prefix)).unwrap();
        fs::write(&compact, serde_json::to_vec(&parsed).unwrap()).unwrap();

        let next = write_payload(&temp.0, 3, prefix);
        let cases = [
            (
                "the same sequence",
                write_payload(&temp.0, 2, prefix),
                Previous::Envelope(out.as_path()),
                now,
                "must be higher",
            ),
            (
                "a lower sequence",
                write_payload(&temp.0, 1, prefix),
                Previous::Envelope(out.as_path()),
                now,
                "must be higher",
            ),
            (
                "--first over an existing file",
                next.clone(),
                Previous::First,
                now,
                "already exists",
            ),
            (
                "a previous envelope no trusted key signed",
                next.clone(),
                Previous::Envelope(foreign.as_path()),
                now,
                "the previous envelope",
            ),
            (
                "an expiry 6 days away",
                next.clone(),
                Previous::Envelope(out.as_path()),
                days_before_expiry(6),
                "7 to 100 days",
            ),
            (
                "an expiry 101 days away",
                next.clone(),
                Previous::Envelope(out.as_path()),
                days_before_expiry(101),
                "7 to 100 days",
            ),
            (
                "a URL outside the release prefix",
                outside,
                Previous::Envelope(out.as_path()),
                now,
                "the URL",
            ),
            (
                "a payload not in canonical form",
                compact,
                Previous::Envelope(out.as_path()),
                now,
                "canonical form",
            ),
        ];
        for (case, payload, previous, at, expected) in cases {
            let request = SignRequest {
                payload: &payload,
                out: &out,
                previous,
            };
            let error = sign(&request, &key, &trust, at).unwrap_err().to_string();
            assert!(error.contains(expected), "{case}: {error}");
            assert_eq!(fs::read(&out).unwrap(), published, "{case}");
        }

        // Higher than the previous envelope, but below the compiled floor:
        // the app would refuse it as outdated.
        let floor = Trust::new(vec![key.verifying_key()], 4).unwrap();
        let request = SignRequest {
            payload: &next,
            out: &out,
            previous: Previous::Envelope(&out),
        };
        let error = sign(&request, &key, &floor, now).unwrap_err().to_string();
        assert!(error.contains("MIN_SEQUENCE"), "{error}");
        assert_eq!(fs::read(&out).unwrap(), published);

        // A higher sequence replaces its own previous envelope, at both ends
        // of the lifetime.
        for at in [days_before_expiry(7), days_before_expiry(100)] {
            fs::write(&out, &published).unwrap();
            let request = SignRequest {
                payload: &next,
                out: &out,
                previous: Previous::Envelope(&out),
            };
            assert_eq!(sign(&request, &key, &trust, at).unwrap().sequence, 3);
            assert_eq!(
                verify(&out, Some(next.as_path()), &trust, at)
                    .unwrap()
                    .sequence,
                3
            );
        }
    }

    #[test]
    fn a_payload_with_notes_signs_verifies_and_reaches_the_app_byte_for_byte() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let notes = temp.0.join("notes");
        fs::create_dir(&notes).unwrap();
        // An inner line feed and non-ASCII text, so JSON escaping is covered.
        let note = "Security fixes.\nCurl 8.18 \u{2014} na\u{ef}ve \u{201c}quotes\u{201d}.";
        fs::write(notes.join("php-8.5.12-ck1.txt"), format!("{note}\n")).unwrap();
        let payload = write_payload_with_notes(&temp.0, 1, release_prefix().unwrap(), Some(&notes));
        let (_, read_back) = payload::read(&payload).unwrap();
        assert_eq!(read_back.runtimes[0].notes.as_deref(), Some(note));

        let out = temp.0.join("catalog-v1.json");
        let request = SignRequest {
            payload: &payload,
            out: &out,
            previous: Previous::First,
        };
        sign(&request, &key, &trust, now).unwrap();
        verify(&out, Some(payload.as_path()), &trust, now).unwrap();
        let catalog = accept(&TempDir::new(), &trust, &fs::read(&out).unwrap(), now).unwrap();
        assert_eq!(catalog.runtimes()[0].notes.as_deref(), Some(note));
    }

    #[test]
    fn an_app_entry_on_our_own_release_signs_and_reaches_the_app_and_a_foreign_one_is_refused() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let prefix = release_prefix().unwrap();
        let payload = write_payload_with_app(&temp.0, 1, prefix);
        let out = temp.0.join("catalog-v1.json");
        let request = SignRequest {
            payload: &payload,
            out: &out,
            previous: Previous::First,
        };
        sign(&request, &key, &trust, now).unwrap();
        verify(&out, Some(payload.as_path()), &trust, now).unwrap();
        let catalog = accept(&TempDir::new(), &trust, &fs::read(&out).unwrap(), now).unwrap();
        let (_, read_back) = payload::read(&payload).unwrap();
        assert_eq!(catalog.app(), read_back.app.as_ref());
        let app = catalog.app().unwrap();
        assert_eq!(
            (app.version.as_str(), app.notes.as_str()),
            ("0.3.0", APP_NOTE)
        );
        assert_eq!(
            app.artifacts[0].url,
            format!("{prefix}v0.3.0/ck-dev_0.3.0_amd64.deb")
        );

        // The runtimes stay on our release; only the app's URL moves, to
        // another repository (which the app's download policy allows) or to
        // a runtime's release.
        let moved = |name: &str, url: String| {
            let (_, mut changed) = payload::read(&payload).unwrap();
            changed.app.as_mut().unwrap().artifacts[0].url = url;
            let path = temp.0.join(name);
            payload::write(&changed, &path).unwrap();
            path
        };
        let foreign = moved(
            "foreign.json",
            "https://github.com/someone/else/releases/download/v0.3.0/ck-dev_0.3.0_amd64.deb"
                .to_owned(),
        );
        let runtime_release = moved(
            "runtime-release.json",
            format!("{prefix}php-8.5.12-ck1/ck-dev_0.3.0_amd64.deb"),
        );
        let fresh = temp.0.join("fresh.json");
        for (case, payload) in [
            ("another repository", &foreign),
            ("a runtime's release", &runtime_release),
        ] {
            let request = SignRequest {
                payload,
                out: &fresh,
                previous: Previous::First,
            };
            let error = sign(&request, &key, &trust, now).unwrap_err().to_string();
            assert!(error.contains("the app entry 0.3.0"), "{case}: {error}");
            assert!(fs::symlink_metadata(&fresh).is_err(), "{case}");
        }
    }

    #[test]
    fn sign_and_verify_refuse_a_field_payload_build_never_writes() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let canonical = write_payload_with_app(&temp.0, 1, release_prefix().unwrap());
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(&canonical).unwrap()).unwrap();
        let out = temp.0.join("catalog-v1.json");
        for at in [
            "",
            "/runtimes/0",
            "/runtimes/0/artifacts/0",
            "/app",
            "/app/artifacts/0",
        ] {
            let mut extended = value.clone();
            extended
                .pointer_mut(at)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("mirror".to_owned(), serde_json::Value::Bool(true));
            let bytes = to_pretty_json(&extended).unwrap();
            let path = temp.0.join("extended.json");
            fs::write(&path, &bytes).unwrap();
            let request = SignRequest {
                payload: &path,
                out: &out,
                previous: Previous::First,
            };
            let error = sign(&request, &key, &trust, now).unwrap_err().to_string();
            assert!(
                error.contains("never writes") && error.contains("mirror"),
                "{at:?}: {error}"
            );
            assert!(fs::symlink_metadata(&out).is_err(), "{at:?}");

            // Signed by hand, `verify` refuses it too.
            let signature = key
                .sign(&[SIGNING_CONTEXT, bytes.as_slice()].concat())
                .unwrap();
            let id = key_id(&key.verifying_key());
            let envelope = to_pretty_json(&EnvelopeOut {
                format: FORMAT,
                key_id: &id,
                payload: STANDARD.encode(&bytes),
                signature: STANDARD.encode(signature.to_bytes()),
            })
            .unwrap();
            let signed = temp.0.join("extended-envelope.json");
            fs::write(&signed, envelope).unwrap();
            let error = verify(&signed, None, &trust, now).unwrap_err().to_string();
            assert!(error.contains("never writes"), "{at:?}: {error}");
        }
    }

    /// Writes the canonical payload `dir/<file>` of PHP builds `versions`
    /// on Linux x86_64, with the app entry of release `app` when given.
    fn write_versions(
        dir: &Path,
        file: &str,
        sequence: u64,
        versions: &[&str],
        app: Option<&str>,
    ) -> PathBuf {
        let descriptors: Vec<Descriptor> = versions
            .iter()
            .map(|text| {
                let name = RuntimeName::new("php").unwrap();
                let version = RuntimeVersion::new(*text).unwrap();
                Descriptor {
                    schema: DESCRIPTOR_SCHEMA,
                    file: asset_file_name(&name, &version, APP_PLATFORM),
                    name,
                    version,
                    license: "PHP-3.01".to_owned(),
                    os: APP_PLATFORM.os,
                    cpu: APP_PLATFORM.arch,
                    sha256: Sha256Digest::of(text.as_bytes()),
                    size: 31_457_280,
                    format: ArchiveFormat::TarGz,
                }
            })
            .collect();
        let notes = dir.join("versions-notes");
        fs::create_dir_all(&notes).unwrap();
        let app = app.map(|version| {
            fs::write(
                notes.join(format!("ck-dev-{version}.txt")),
                "Reads dated builds.\n",
            )
            .unwrap();
            AppRelease {
                version: version.to_owned(),
                platform: APP_PLATFORM,
                sha256: Sha256Digest::of(version.as_bytes()),
                size: 11_450_168,
            }
        });
        let spec = PayloadSpec {
            prefix: release_prefix().unwrap(),
            sequence,
            expires: EXPIRES,
            notes: Some(&notes),
        };
        let built = payload::assemble_with_app(
            &descriptors,
            app.as_ref(),
            &spec,
            &TransportPolicy::current(Profile::Standard),
        )
        .unwrap();
        let path = dir.join(file);
        payload::write(&built, &path).unwrap();
        path
    }

    #[test]
    fn the_first_dated_build_is_signed_only_beside_app_1_0_0_or_after_another() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let sign_to = |payload: &Path, out: &str, previous: Previous<'_>| {
            let out = temp.0.join(out);
            let request = SignRequest {
                payload,
                out: &out,
                previous,
            };
            sign(&request, &key, &trust, now).map(|_| out)
        };
        let ck = write_versions(&temp.0, "ck-1.json", 1, &["8.5.13-ck3"], None);
        let previous_ck = sign_to(&ck, "previous-ck.json", Previous::First).unwrap();
        let opener = write_versions(
            &temp.0,
            "opener-1.json",
            1,
            &["8.5.13-20261227-01"],
            Some("1.0.0"),
        );
        let previous_dated = sign_to(&opener, "previous-dated.json", Previous::First).unwrap();

        let dated = &["8.5.13-20261227-02"];
        let dated_no_app = write_versions(&temp.0, "dated-2.json", 2, dated, None);
        let dated_old_app = write_versions(&temp.0, "old-app-2.json", 2, dated, Some("0.3.1"));
        let dated_new_app = write_versions(&temp.0, "new-app-2.json", 2, dated, Some("1.0.0"));
        let ck_next = write_versions(&temp.0, "ck-2.json", 2, &["8.5.13-ck4"], None);

        let passes = [
            (
                "after a dated catalog",
                &dated_no_app,
                Previous::Envelope(&previous_dated),
            ),
            (
                "beside app 1.0.0",
                &dated_new_app,
                Previous::Envelope(&previous_ck),
            ),
            ("no dated build", &ck_next, Previous::Envelope(&previous_ck)),
        ];
        for (index, (case, payload, previous)) in passes.into_iter().enumerate() {
            sign_to(payload, &format!("pass-{index}.json"), previous)
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        }

        let refusals = [
            (
                "--first, no app entry",
                &dated_no_app,
                Previous::First,
                "(this payload has no app entry)",
            ),
            (
                "an app older than 1.0.0",
                &dated_old_app,
                Previous::Envelope(&previous_ck),
                "php 8.5.13-20261227-02 would be the first dated build in the catalog",
            ),
            (
                "no app entry after an undated catalog",
                &dated_no_app,
                Previous::Envelope(&previous_ck),
                "(this payload has no app entry)",
            ),
        ];
        for (index, (case, payload, previous, reason)) in refusals.into_iter().enumerate() {
            let out = format!("refused-{index}.json");
            let error = sign_to(payload, &out, previous).unwrap_err().to_string();
            assert!(error.contains(reason), "{case}: {error}");
            assert!(fs::symlink_metadata(temp.0.join(&out)).is_err(), "{case}");
        }

        // A version the app cannot order, at the URL its name and version
        // give it.
        let (_, mut unorderable) = payload::read(&ck_next).unwrap();
        let runtime = &mut unorderable.runtimes[0];
        runtime.version = RuntimeVersion::new("8.5-ck1").unwrap();
        runtime.artifacts[0].url = payload::artifact_url(
            release_prefix().unwrap(),
            &runtime.name,
            &runtime.version,
            APP_PLATFORM,
            &TransportPolicy::current(Profile::Standard),
        )
        .unwrap();
        let path = temp.0.join("unorderable.json");
        payload::write(&unorderable, &path).unwrap();
        let error = sign_to(
            &path,
            "unorderable-out.json",
            Previous::Envelope(&previous_ck),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("php 8.5-ck1 is not a version the app can order"),
            "{error}"
        );
    }

    #[test]
    fn the_first_node_or_postgresql_is_signed_only_beside_app_1_0_3() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        // A PHP payload whose one runtime is renamed to Node, at the URL
        // its new name and version give it.
        let with_node = |app: &str, file: &str| {
            let php = write_versions(
                &temp.0,
                &format!("php-{file}"),
                1,
                &["8.5.13-ck3"],
                Some(app),
            );
            let (_, mut node) = payload::read(&php).unwrap();
            let runtime = &mut node.runtimes[0];
            runtime.name = RuntimeName::new("node").unwrap();
            runtime.version = RuntimeVersion::new("22.24.0-20261230-01").unwrap();
            runtime.artifacts[0].url = payload::artifact_url(
                release_prefix().unwrap(),
                &runtime.name,
                &runtime.version,
                APP_PLATFORM,
                &TransportPolicy::current(Profile::Standard),
            )
            .unwrap();
            let path = temp.0.join(file);
            payload::write(&node, &path).unwrap();
            path
        };
        let sign_first = |payload: &Path, out: &str| {
            let out = temp.0.join(out);
            let request = SignRequest {
                payload,
                out: &out,
                previous: Previous::First,
            };
            sign(&request, &key, &trust, now).map(|_| out)
        };

        let error = sign_first(&with_node("1.0.2", "node-old-app.json"), "refused.json")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "node 22.24.0-20261230-01 would be the first Node or PostgreSQL runtime in the \
                 catalog, and apps older than 1.0.3 cannot run it"
            ),
            "{error}"
        );
        assert!(fs::symlink_metadata(temp.0.join("refused.json")).is_err());
        sign_first(&with_node("1.0.3", "node-new-app.json"), "signed.json").unwrap();
    }

    #[test]
    fn an_app_entry_older_than_the_previous_catalogs_is_refused() {
        let temp = TempDir::new();
        let key = new_key();
        let trust = trusting(&key);
        let now = days_before_expiry(90);
        let sign_to = |payload: &Path, out: &str, previous: Previous<'_>| {
            let out = temp.0.join(out);
            let request = SignRequest {
                payload,
                out: &out,
                previous,
            };
            sign(&request, &key, &trust, now).map(|_| out)
        };
        let runtimes = &["8.5.13-ck3"];
        let v1 = write_versions(&temp.0, "app-1.json", 1, runtimes, Some("1.0.0"));
        let previous = sign_to(&v1, "previous-app.json", Previous::First).unwrap();

        let same = write_versions(&temp.0, "same-2.json", 2, runtimes, Some("1.0.0"));
        let newer = write_versions(&temp.0, "newer-2.json", 2, runtimes, Some("1.0.1"));
        let none = write_versions(&temp.0, "none-2.json", 2, runtimes, None);
        for (case, payload) in [
            ("the same app", &same),
            ("a newer app", &newer),
            ("no app entry", &none),
        ] {
            sign_to(payload, "pass.json", Previous::Envelope(&previous))
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        }

        let older = write_versions(&temp.0, "older-2.json", 2, runtimes, Some("0.3.1"));
        let error = sign_to(&older, "older-out.json", Previous::Envelope(&previous))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "the app entry 0.3.1 is older than the previous catalog's 1.0.0; an app release \
                 only moves forward"
            ),
            "{error}"
        );
        assert!(fs::symlink_metadata(temp.0.join("older-out.json")).is_err());
    }

    #[test]
    fn a_summary_counts_the_payload_and_prints_the_expiry_in_rfc_3339() {
        let artifact = |os, arch| Artifact {
            os,
            arch,
            url: String::new(),
            sha256: Sha256Digest::of(b"php"),
            size: 3,
            format: ArchiveFormat::TarGz,
        };
        let runtime = |version: &str, artifacts| Runtime {
            name: RuntimeName::new("php").unwrap(),
            version: RuntimeVersion::new(version).unwrap(),
            license: "PHP-3.01".to_owned(),
            notes: None,
            artifacts,
        };
        let payload = Payload {
            schema: SCHEMA,
            sequence: 4,
            // 2027-01-31T00:00:00Z.
            expires: 1_801_353_600,
            runtimes: vec![
                runtime("7.4.33-ck1", vec![artifact(Os::Linux, Arch::X86_64)]),
                runtime(
                    "8.5.12-ck1",
                    vec![
                        artifact(Os::Linux, Arch::X86_64),
                        artifact(Os::Macos, Arch::Aarch64),
                    ],
                ),
            ],
            app: None,
        };
        let summary = Summary::new("0123456789abcdef".to_owned(), &payload);
        assert_eq!(
            summary.render().unwrap(),
            "key_id\t0123456789abcdef\nsequence\t4\nexpires\t2027-01-31T00:00:00Z\nruntimes\t2\nartifacts\t3\n"
        );
        let far = Summary {
            expires: u64::MAX,
            ..summary
        };
        assert!(far.render().is_err());
    }
}
