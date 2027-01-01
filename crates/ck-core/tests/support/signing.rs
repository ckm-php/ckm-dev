//! Throwaway keys and catalog envelopes for tests, shared by `#[path]`, so it names no ck-core
//! item. No non-test build contains it.
#![allow(dead_code, reason = "each test crate uses part of this helper")]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

pub struct TestKey(SigningKey);

impl TestKey {
    pub fn generate() -> Self {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).expect("OS randomness");
        Self(SigningKey::from_bytes(&seed))
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.0.verifying_key()
    }

    pub fn key_id(&self) -> String {
        sha256_hex(self.verifying_key().as_bytes())[..16].to_owned()
    }

    pub fn sign(&self, context: &[u8], payload: &[u8]) -> Envelope {
        let message = [context, payload].concat();
        Envelope {
            format: 1,
            key_id: self.key_id(),
            payload: payload.to_vec(),
            signature: self.0.sign(&message).to_bytes().to_vec(),
            extra: Map::new(),
        }
    }
}

/// A test breaks one field, then encodes.
pub struct Envelope {
    pub format: u64,
    pub key_id: String,
    pub payload: Vec<u8>,
    pub signature: Vec<u8>,
    /// Fields a valid envelope never has.
    pub extra: Map<String, Value>,
}

impl Envelope {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut object = Map::new();
        object.insert("format".to_owned(), json!(self.format));
        object.insert("key_id".to_owned(), json!(self.key_id));
        object.insert("payload".to_owned(), json!(STANDARD.encode(&self.payload)));
        object.insert(
            "signature".to_owned(),
            json!(STANDARD.encode(&self.signature)),
        );
        object.extend(self.extra.clone());
        serde_json::to_vec(&Value::Object(object)).expect("an envelope encodes")
    }
}

pub fn payload(sequence: u64, expires: u64, runtimes: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1,
        "sequence": sequence,
        "expires": expires,
        "runtimes": runtimes,
    }))
    .expect("a payload encodes")
}

pub fn runtime(name: &str, version: &str, artifacts: Value) -> Value {
    json!({
        "name": name,
        "version": version,
        "license": "MIT",
        "artifacts": artifacts,
    })
}

pub fn artifact(os: &str, arch: &str, url: &str, format: &str, bytes: &[u8]) -> Value {
    json!({
        "os": os,
        "arch": arch,
        "url": url,
        "sha256": sha256_hex(bytes),
        "size": bytes.len(),
        "format": format,
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
