//! Producing packages: fill in the per-file digest list, serialize the
//! manifest once, and sign those exact bytes.  Used by the `screentra-addon`
//! CLI and by the tests.

use super::container::{encode_package, RawPackage, SignatureEnvelope};
use super::crypto::{self, SigningKey, ALG};
use super::manifest::{PackageManifest, SIGNING_FORMAT};
use super::{sha256_hex, PkgError, PkgResult};
use std::collections::BTreeMap;

/// Compute `files` from the actual bytes, stamp the signing format, validate,
/// and serialize deterministically (these bytes are what gets signed).
pub fn finalize_manifest(
    mut manifest: PackageManifest,
    files: &BTreeMap<String, Vec<u8>>,
) -> PkgResult<Vec<u8>> {
    manifest.files = files
        .iter()
        .map(|(path, data)| (path.clone(), format!("sha256:{}", sha256_hex(data))))
        .collect();
    manifest.signing = Some(super::manifest::Signing { format: SIGNING_FORMAT.to_string() });
    manifest.validate()?;
    let mut bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|_| PkgError::new("invalid_manifest", "cannot encode manifest"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn sign_manifest_bytes(manifest_bytes: &[u8], key: &SigningKey, signed_at: &str) -> PkgResult<Vec<u8>> {
    let envelope = SignatureEnvelope {
        key_id: key.key_id(),
        alg: ALG.to_string(),
        sig: crypto::b64_encode(&key.sign(manifest_bytes)),
        signed_at: signed_at.to_string(),
    };
    serde_json::to_vec_pretty(&envelope).map_err(|_| PkgError::new("bad_signature", "cannot encode signature"))
}

/// Build a complete signed archive from a manifest template and file contents.
pub fn build_signed_package(
    template: PackageManifest,
    files: &BTreeMap<String, Vec<u8>>,
    key: &SigningKey,
    signed_at: &str,
) -> PkgResult<Vec<u8>> {
    let manifest_bytes = finalize_manifest(template, files)?;
    let signature = sign_manifest_bytes(&manifest_bytes, key, signed_at)?;
    encode_package(&manifest_bytes, Some(&signature), files)
}

/// Re-sign an existing package (replacing any previous signature).
pub fn resign(raw: &RawPackage, key: &SigningKey, signed_at: &str) -> PkgResult<Vec<u8>> {
    let signature = sign_manifest_bytes(&raw.manifest_bytes, key, signed_at)?;
    encode_package(&raw.manifest_bytes, Some(&signature), &raw.files)
}
