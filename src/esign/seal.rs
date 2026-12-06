//! Tamper-evident seal: SHA-256 of the canonical signed content and of the
//! PDF bytes, plus an Ed25519 signature by a server key over both.
//!
//! The private key lives on disk (PKCS#8, mode 0600) beside the data, never in
//! the database, so a database dump alone cannot forge seals. Public keys are
//! recorded in `esign_keys` so old seals stay verifiable after a key rotation.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const SEAL_ALG: &str = "ed25519-sha256-v1";

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// JSON with object keys sorted at every level, no whitespace.
pub fn canonical_json(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for k in keys { out.insert(k.clone(), sort(&m[k])); }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    // Build the string by hand so the output does not depend on whether
    // serde_json's preserve_order feature is enabled somewhere in the tree.
    fn emit(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    out.push_str(&Value::String((*k).clone()).to_string());
                    out.push(':');
                    emit(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    emit(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    emit(&sort(v), &mut out);
    out
}

pub fn seal_message(doc_id: &str, revision: i64, content_sha256: &str, pdf_sha256: &str) -> Vec<u8> {
    format!("screentra-esign-seal-v1|{doc_id}|{revision}|{content_sha256}|{pdf_sha256}").into_bytes()
}

pub struct SealKey {
    pair: Ed25519KeyPair,
    pub public_b64: String,
    pub fingerprint: String,
}

impl SealKey {
    pub fn from_pkcs8(der: &[u8]) -> Result<Self, String> {
        let pair = Ed25519KeyPair::from_pkcs8(der).map_err(|_| "Bad e-sign seal key".to_string())?;
        let public = pair.public_key().as_ref().to_vec();
        Ok(Self { public_b64: base64::engine::general_purpose::STANDARD.encode(&public), fingerprint: fingerprint(&public), pair })
    }
    pub fn generate() -> Result<(Self, Vec<u8>), String> {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "Could not generate a seal key".to_string())?;
        let der = der.as_ref().to_vec();
        Ok((Self::from_pkcs8(&der)?, der))
    }
    pub fn sign(&self, msg: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.pair.sign(msg).as_ref())
    }
}

/// `SHA256:` + first 16 bytes of the public key hash, hex, colon-free.
pub fn fingerprint(public: &[u8]) -> String {
    format!("SHA256:{}", &sha256_hex(public)[..32])
}

pub fn verify(public_b64: &str, msg: &[u8], sig_b64: &str) -> bool {
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(pk), Ok(sig)) = (b64.decode(public_b64), b64.decode(sig_b64)) else { return false };
    UnparsedPublicKey::new(&ED25519, pk).verify(msg, &sig).is_ok()
}

pub fn key_path() -> PathBuf {
    if let Ok(p) = std::env::var("SCREENTRA_ESIGN_KEY_PATH") {
        if !p.trim().is_empty() { return PathBuf::from(p); }
    }
    let data = std::env::var("SIGNAGE_DATA_DIR").unwrap_or_else(|_| "/home/board/data".into());
    Path::new(&data).join("esign").join("seal-ed25519.pk8")
}

/// Load the seal key, creating it (0600) on first use.
pub fn load_or_create(path: &Path) -> Result<SealKey, String> {
    if let Ok(der) = std::fs::read(path) {
        return SealKey::from_pkcs8(&der);
    }
    let (key, der) = SealKey::generate()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        #[cfg(unix)]
        { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)); }
    }
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
        let mut f = opts.open(&tmp).map_err(|e| format!("write seal key: {e}"))?;
        f.write_all(&der).map_err(|e| format!("write seal key: {e}"))?;
        f.sync_all().ok();
    }
    // Do not overwrite a key another process created meanwhile.
    if path.exists() {
        let _ = std::fs::remove_file(&tmp);
        return SealKey::from_pkcs8(&std::fs::read(path).map_err(|e| e.to_string())?);
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("install seal key: {e}"))?;
    Ok(key)
}
