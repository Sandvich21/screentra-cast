//! Ed25519 signing and verification on top of `ring` (already in the
//! dependency tree through rustls) — no shelling out to `openssl`.
//!
//! Public keys travel as raw 32 bytes (base64 in trust files) or as the
//! SPKI PEM that `openssl pkey -pubout` writes (used by the v1 global key).
//! Private keys are PKCS#8 PEM, mode 0600.

use super::{io_err, PkgError, PkgResult};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use std::path::Path;

pub const ALG: &str = "ed25519";
/// DER prefix of an Ed25519 SubjectPublicKeyInfo; the 32 raw key bytes follow.
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

pub fn b64_encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn b64_decode(text: &str) -> PkgResult<Vec<u8>> {
    B64.decode(text.trim()).map_err(|_| PkgError::new("invalid_base64", "invalid base64 value"))
}

/// Stable key identifier: `ed25519:` + first 16 hex digits of SHA-256(raw public key).
pub fn key_id(public_key: &[u8]) -> String {
    format!("{ALG}:{}", &super::sha256_hex(public_key)[..16])
}

pub fn verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    if public_key.len() != 32 || signature.len() != 64 {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key).verify(message, signature).is_ok()
}

pub struct SigningKey {
    pair: Ed25519KeyPair,
}

impl SigningKey {
    /// Generate a key; returns it with its PKCS#8 encoding.
    pub fn generate() -> PkgResult<(SigningKey, Vec<u8>)> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| PkgError::new("keygen", "key generation failed"))?;
        let bytes = pkcs8.as_ref().to_vec();
        Ok((Self::from_pkcs8(&bytes)?, bytes))
    }

    pub fn from_pkcs8(bytes: &[u8]) -> PkgResult<SigningKey> {
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(bytes)
            .map_err(|_| PkgError::new("invalid_key", "invalid private key"))?;
        Ok(SigningKey { pair })
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    pub fn key_id(&self) -> String {
        key_id(self.pair.public_key().as_ref())
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.pair.sign(message).as_ref().to_vec()
    }
}

fn pem_wrap(label: &str, der: &[u8]) -> String {
    let body = B64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn pem_unwrap(label: &str, pem: &str) -> PkgResult<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).ok_or_else(|| PkgError::new("invalid_pem", "missing PEM header"))? + begin.len();
    let stop = pem.find(&end).ok_or_else(|| PkgError::new("invalid_pem", "missing PEM footer"))?;
    if stop < start {
        return Err(PkgError::new("invalid_pem", "malformed PEM"));
    }
    let body: String = pem[start..stop].chars().filter(|c| !c.is_whitespace()).collect();
    b64_decode(&body)
}

pub fn public_key_to_spki_pem(public_key: &[u8]) -> String {
    let mut der = SPKI_PREFIX.to_vec();
    der.extend_from_slice(public_key);
    pem_wrap("PUBLIC KEY", &der)
}

/// Parse an Ed25519 SPKI PEM public key into its raw 32 bytes.
pub fn public_key_from_spki_pem(pem: &str) -> PkgResult<Vec<u8>> {
    let der = pem_unwrap("PUBLIC KEY", pem)?;
    if der.len() != SPKI_PREFIX.len() + 32 || der[..SPKI_PREFIX.len()] != SPKI_PREFIX {
        return Err(PkgError::new("invalid_key", "not an Ed25519 public key"));
    }
    Ok(der[SPKI_PREFIX.len()..].to_vec())
}

pub fn private_key_to_pem(pkcs8: &[u8]) -> String {
    pem_wrap("PRIVATE KEY", pkcs8)
}

pub fn signing_key_from_pem(pem: &str) -> PkgResult<SigningKey> {
    SigningKey::from_pkcs8(&pem_unwrap("PRIVATE KEY", pem)?)
}

/// Write a file that must not already exist, mode 0600 on Unix.
pub fn write_new_private_file(path: &Path, contents: &[u8]) -> PkgResult<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| io_err("create key file", e))?;
    file.write_all(contents).map_err(|e| io_err("write key file", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify_round_trip_and_reject_tampering() {
        let (key, pkcs8) = SigningKey::generate().unwrap();
        let again = SigningKey::from_pkcs8(&pkcs8).unwrap();
        assert_eq!(key.public_key(), again.public_key());
        let signature = key.sign(b"message");
        assert!(verify(&key.public_key(), b"message", &signature));
        assert!(!verify(&key.public_key(), b"messagf", &signature));
        let mut bad = signature.clone();
        bad[0] ^= 1;
        assert!(!verify(&key.public_key(), b"message", &bad));
        assert!(!verify(&key.public_key(), b"message", &signature[..63]));
        assert!(!verify(&key.public_key()[..31], b"message", &signature));
        let (other, _) = SigningKey::generate().unwrap();
        assert!(!verify(&other.public_key(), b"message", &signature));
    }

    #[test]
    fn pem_round_trips() {
        let (key, pkcs8) = SigningKey::generate().unwrap();
        let public = public_key_from_spki_pem(&public_key_to_spki_pem(&key.public_key())).unwrap();
        assert_eq!(public, key.public_key());
        let restored = signing_key_from_pem(&private_key_to_pem(&pkcs8)).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
        assert!(public_key_from_spki_pem("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err());
        assert!(public_key_from_spki_pem("garbage").is_err());
        assert!(key.key_id().starts_with("ed25519:") && key.key_id().len() == 8 + 16);
    }
}
