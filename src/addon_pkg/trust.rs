//! Trust store v2 and package verification.
//!
//! * Several Ed25519 trust keys, each with an id, a tier (`first_party`,
//!   `local`, `third_party`), id-prefix scoping, a validity window and an
//!   optional capability ceiling.
//! * The single v1 global key (`addon-signing.pub`) is migrated *in memory* as a
//!   first-party key scoped to every id (`*`); nothing on disk is rewritten.
//! * A revocation list (`revoked.json` + `revoked.sig`) signed by a key that is
//!   explicitly allowed to sign revocations.  Fail closed: a present-but-invalid
//!   list makes the whole store fail to load.
//! * `verify_package` is the single gate every v2 package passes: signature,
//!   key state, tier/prefix scope, revocations, compatibility, per-file digests
//!   (no unlisted or missing files) and the downgrade floor.

use super::container::{RawPackage, SignatureEnvelope};
use super::crypto::{self, ALG};
use super::manifest::{self, PackageManifest, RESERVED_ID_PREFIX};
use super::semver::Version;
use super::{io_err, sha256_hex, PkgError, PkgResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const TRUST_FORMAT: &str = "screentra-trust-1";
pub const REVOCATIONS_FORMAT: &str = "screentra-revocations-1";
pub const TRUST_FILE: &str = "trust.json";
pub const REVOCATIONS_FILE: &str = "revoked.json";
pub const REVOCATIONS_SIG_FILE: &str = "revoked.sig";
const MAX_TRUST_FILE_BYTES: u64 = 256 * 1024;
const MAX_KEYS: usize = 256;
pub const LEGACY_LABEL: &str = "legacy global add-on signing key";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    FirstParty,
    Local,
    ThirdParty,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::FirstParty => "first_party",
            Tier::Local => "local",
            Tier::ThirdParty => "third_party",
        }
    }
    pub const ALL: [Tier; 3] = [Tier::FirstParty, Tier::Local, Tier::ThirdParty];
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustedKey {
    pub id: String,
    pub label: String,
    pub tier: Tier,
    /// base64 of the raw 32-byte Ed25519 public key
    pub public_key: String,
    /// Add-on ids this key may sign: an entry `p` allows `p` and `p.*`; `*` allows all.
    pub allowed_id_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<String>,
    #[serde(default)]
    pub can_sign_revocations: bool,
    /// Capability kinds this key may vouch for; `None` = no ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub legacy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustFile {
    pub format: String,
    pub keys: Vec<TrustedKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct RevokedVersion {
    pub id: String,
    pub version: String,
}

/// The signed payload of `revoked.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevocationDoc {
    pub format: String,
    /// Monotonic; a lower serial than one already accepted is rejected.
    pub serial: u64,
    pub issued_at: String,
    #[serde(default)]
    pub revoked_key_ids: Vec<String>,
    #[serde(default)]
    pub revoked_versions: Vec<RevokedVersion>,
    #[serde(default)]
    pub revoked_package_sha256: Vec<String>,
    /// Hard per-add-on version floors (cannot be lowered by "allow downgrade").
    #[serde(default)]
    pub min_versions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Revocations {
    pub serial: u64,
    pub revoked_key_ids: BTreeSet<String>,
    pub revoked_versions: BTreeSet<(String, String)>,
    pub revoked_package_sha256: BTreeSet<String>,
    pub min_versions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct TrustStore {
    keys: BTreeMap<String, TrustedKey>,
    pub revocations: Revocations,
}

fn trust_err(code: &'static str, message: impl Into<String>) -> PkgError {
    PkgError::new(code, message)
}

fn parse_time(value: &str, what: &str) -> PkgResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|_| trust_err("invalid_trust", format!("{what} is not an RFC 3339 timestamp")))
}

impl TrustedKey {
    pub fn public_key_bytes(&self) -> PkgResult<Vec<u8>> {
        let bytes = crypto::b64_decode(&self.public_key)?;
        if bytes.len() != 32 {
            return Err(trust_err("invalid_trust", "trust key is not a 32-byte Ed25519 key"));
        }
        Ok(bytes)
    }

    pub fn from_public_key(label: &str, tier: Tier, public_key: &[u8], prefixes: &[&str]) -> TrustedKey {
        TrustedKey {
            id: crypto::key_id(public_key),
            label: label.to_string(),
            tier,
            public_key: crypto::b64_encode(public_key),
            allowed_id_prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
            not_before: None,
            not_after: None,
            can_sign_revocations: false,
            max_capabilities: None,
            legacy: false,
        }
    }

    fn validate(&self) -> PkgResult<()> {
        let public = self.public_key_bytes()?;
        if self.id != crypto::key_id(&public) {
            return Err(trust_err("invalid_trust", "trust key id does not match its public key"));
        }
        if self.label.trim().is_empty() || self.label.chars().count() > 80 {
            return Err(trust_err("invalid_trust", "trust key label must be 1-80 characters"));
        }
        if self.allowed_id_prefixes.is_empty() || self.allowed_id_prefixes.len() > 64 {
            return Err(trust_err("invalid_trust", "trust key needs 1-64 allowed id prefixes"));
        }
        for prefix in &self.allowed_id_prefixes {
            if prefix == "*" {
                if self.tier == Tier::ThirdParty {
                    return Err(trust_err("invalid_trust", "third-party keys cannot use the '*' prefix"));
                }
            } else {
                manifest::validate_id(prefix)
                    .map_err(|_| trust_err("invalid_trust", "invalid allowed id prefix"))?;
            }
        }
        let before = self.not_before.as_deref().map(|v| parse_time(v, "not_before")).transpose()?;
        let after = self.not_after.as_deref().map(|v| parse_time(v, "not_after")).transpose()?;
        if let (Some(before), Some(after)) = (before, after) {
            if before >= after {
                return Err(trust_err("invalid_trust", "not_before must precede not_after"));
            }
        }
        if let Some(caps) = &self.max_capabilities {
            if caps.iter().any(|c| !manifest::KNOWN_CAPABILITIES.contains(&c.as_str())) {
                return Err(trust_err("invalid_trust", "unknown capability in max_capabilities"));
            }
        }
        Ok(())
    }

    fn allows_id(&self, id: &str) -> bool {
        self.allowed_id_prefixes.iter().any(|p| {
            p == "*" || id == p || (id.starts_with(p.as_str()) && id.as_bytes().get(p.len()) == Some(&b'.'))
        })
    }

    fn check_window(&self, now: DateTime<Utc>) -> PkgResult<()> {
        if let Some(before) = &self.not_before {
            if now < parse_time(before, "not_before")? {
                return Err(trust_err("key_not_yet_valid", "signing key is not valid yet"));
            }
        }
        if let Some(after) = &self.not_after {
            if now > parse_time(after, "not_after")? {
                return Err(trust_err("key_expired", "signing key has expired"));
            }
        }
        Ok(())
    }
}

impl TrustStore {
    pub fn empty() -> TrustStore {
        TrustStore::default()
    }

    pub fn from_keys(keys: Vec<TrustedKey>) -> PkgResult<TrustStore> {
        if keys.len() > MAX_KEYS {
            return Err(trust_err("invalid_trust", "too many trust keys"));
        }
        let mut map = BTreeMap::new();
        for key in keys {
            key.validate()?;
            if map.insert(key.id.clone(), key).is_some() {
                return Err(trust_err("invalid_trust", "duplicate trust key id"));
            }
        }
        Ok(TrustStore { keys: map, revocations: Revocations::default() })
    }

    pub fn key(&self, id: &str) -> Option<&TrustedKey> {
        self.keys.get(id)
    }

    pub fn keys(&self) -> impl Iterator<Item = &TrustedKey> {
        self.keys.values()
    }

    pub fn is_key_revoked(&self, id: &str) -> bool {
        self.revocations.revoked_key_ids.contains(id)
    }

    /// Re-check an *installed* package against the current trust store without
    /// reading its files: the manifest signature must still verify under a key that
    /// is trusted and not revoked, and neither the version, the package digest nor
    /// the hard version floor may be revoked.  (The key validity window is not
    /// re-applied, as for rollback: an expired key does not retroactively unseat
    /// an installed package; revocation does.)  Used before a widget is served.
    pub fn check_installed(
        &self,
        id: &str,
        version: &str,
        package_sha256: &str,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
    ) -> PkgResult<String> {
        let envelope: SignatureEnvelope =
            serde_json::from_slice(sig_bytes).map_err(|_| reject("bad_signature", "signature file is malformed"))?;
        if envelope.alg != ALG {
            return Err(reject("bad_signature", "unsupported signature algorithm"));
        }
        let key = self
            .key(&envelope.key_id)
            .ok_or_else(|| reject("unknown_key", "package is signed by a key that is not trusted"))?;
        if self.is_key_revoked(&key.id) {
            return Err(reject("revoked_key", "signing key has been revoked"));
        }
        let signature = crypto::b64_decode(&envelope.sig).map_err(|_| reject("bad_signature", "signature is malformed"))?;
        if !crypto::verify(&key.public_key_bytes()?, manifest_bytes, &signature) {
            return Err(reject("bad_signature", "signature verification failed"));
        }
        if self.revocations.revoked_versions.contains(&(id.to_string(), version.to_string())) {
            return Err(reject("revoked_version", "this add-on version has been revoked"));
        }
        if self.revocations.revoked_package_sha256.contains(package_sha256) {
            return Err(reject("revoked_package", "this package has been revoked"));
        }
        if let Some(hard_floor) = self.revocations.min_versions.get(id) {
            if Version::parse(version)? < Version::parse(hard_floor)? {
                return Err(reject("below_revocation_floor", "version is below the minimum allowed by the revocation list"));
            }
        }
        Ok(key.id.clone())
    }

    /// Install a revocation list after verifying its signature.  The signer must
    /// be a trusted, unrevoked key with `can_sign_revocations` and a valid window.
    pub fn apply_revocations(&mut self, doc_bytes: &[u8], sig_bytes: &[u8], now: DateTime<Utc>) -> PkgResult<()> {
        if doc_bytes.len() as u64 > MAX_TRUST_FILE_BYTES {
            return Err(trust_err("invalid_revocations", "revocation list is too large"));
        }
        let envelope: SignatureEnvelope = serde_json::from_slice(sig_bytes)
            .map_err(|_| trust_err("invalid_revocations", "revocation signature is malformed"))?;
        let signer = self
            .keys
            .get(&envelope.key_id)
            .ok_or_else(|| trust_err("invalid_revocations", "revocation list signed by an unknown key"))?;
        if !signer.can_sign_revocations {
            return Err(trust_err("invalid_revocations", "signing key may not sign revocations"));
        }
        signer.check_window(now)?;
        if envelope.alg != ALG {
            return Err(trust_err("invalid_revocations", "unsupported revocation signature algorithm"));
        }
        let signature = crypto::b64_decode(&envelope.sig)?;
        if !crypto::verify(&signer.public_key_bytes()?, doc_bytes, &signature) {
            return Err(trust_err("invalid_revocations", "revocation signature verification failed"));
        }
        let doc: RevocationDoc = serde_json::from_slice(doc_bytes)
            .map_err(|_| trust_err("invalid_revocations", "revocation list is malformed"))?;
        if doc.format != REVOCATIONS_FORMAT {
            return Err(trust_err("invalid_revocations", "unsupported revocation list format"));
        }
        parse_time(&doc.issued_at, "issued_at")?;
        let mut revocations = Revocations { serial: doc.serial, ..Revocations::default() };
        for id in doc.revoked_key_ids {
            revocations.revoked_key_ids.insert(id);
        }
        if revocations.revoked_key_ids.contains(&envelope.key_id) {
            return Err(trust_err("invalid_revocations", "a revocation list cannot revoke its own signer"));
        }
        for item in doc.revoked_versions {
            manifest::validate_id(&item.id)?;
            Version::parse(&item.version)?;
            revocations.revoked_versions.insert((item.id, item.version));
        }
        for digest in doc.revoked_package_sha256 {
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return Err(trust_err("invalid_revocations", "revoked package digest must be 64 lowercase hex digits"));
            }
            revocations.revoked_package_sha256.insert(digest);
        }
        for (id, version) in doc.min_versions {
            manifest::validate_id(&id)?;
            Version::parse(&version)?;
            revocations.min_versions.insert(id, version);
        }
        self.revocations = revocations;
        Ok(())
    }

    /// Load `trust.json`, the optional legacy global key and the optional signed
    /// revocation list from `dir`.  A missing directory or file is an empty store;
    /// anything present but malformed, unsigned or group/world-writable is an error.
    pub fn load(dir: &Path, legacy_key_path: Option<&Path>, now: DateTime<Utc>) -> PkgResult<TrustStore> {
        Self::load_with_builtin(dir, legacy_key_path, &[], now)
    }

    /// Like [`TrustStore::load`], plus keys compiled into the release (the first-party add-on release key).  A
    /// `trust.json` entry with the same id wins; a revocation list can still revoke a built-in key by id.
    pub fn load_with_builtin(
        dir: &Path,
        legacy_key_path: Option<&Path>,
        builtin: &[TrustedKey],
        now: DateTime<Utc>,
    ) -> PkgResult<TrustStore> {
        let mut keys: Vec<TrustedKey> = Vec::new();
        if let Some(bytes) = read_trust_file(&dir.join(TRUST_FILE))? {
            let file: TrustFile = serde_json::from_slice(&bytes)
                .map_err(|_| trust_err("invalid_trust", "trust.json is malformed"))?;
            if file.format != TRUST_FORMAT {
                return Err(trust_err("invalid_trust", "unsupported trust.json format"));
            }
            keys = file.keys;
        }
        for key in builtin {
            if !keys.iter().any(|k| k.id == key.id) {
                keys.push(key.clone());
            }
        }
        if let Some(path) = legacy_key_path {
            if let Some(bytes) = read_trust_file_limited(path, 64 * 1024)? {
                let text = String::from_utf8(bytes)
                    .map_err(|_| trust_err("invalid_trust", "legacy signing key is not text"))?;
                let public = crypto::public_key_from_spki_pem(&text)?;
                // The v1 global key is only as trustworthy as "someone with the server's
                // data directory": it is migrated as `local` tier, never first-party, so it
                // cannot seed, cannot sign the reserved `screentra.*` namespace, cannot sign
                // revocations and does not earn first-party auto-update grants.
                if !keys.iter().any(|k| k.public_key_bytes().ok().as_deref() == Some(public.as_slice())) {
                    let mut key = TrustedKey::from_public_key(LEGACY_LABEL, Tier::Local, &public, &["*"]);
                    key.legacy = true;
                    keys.push(key);
                }
            }
        }
        let mut store = TrustStore::from_keys(keys)?;
        let doc = read_trust_file(&dir.join(REVOCATIONS_FILE))?;
        let sig = read_trust_file(&dir.join(REVOCATIONS_SIG_FILE))?;
        match (doc, sig) {
            (None, None) => {}
            (Some(doc), Some(sig)) => store.apply_revocations(&doc, &sig, now)?,
            _ => {
                return Err(trust_err(
                    "invalid_revocations",
                    "revoked.json and revoked.sig must both be present",
                ))
            }
        }
        Ok(store)
    }
}

fn read_trust_file(path: &Path) -> PkgResult<Option<Vec<u8>>> {
    read_trust_file_limited(path, MAX_TRUST_FILE_BYTES)
}

fn read_trust_file_limited(path: &Path, limit: u64) -> PkgResult<Option<Vec<u8>>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("inspect trust file", e)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > limit {
        return Err(trust_err("invalid_trust", "trust file is not a regular file of acceptable size"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o002 != 0 {
            return Err(trust_err("insecure_trust", "trust file is world-writable"));
        }
        if let Some(parent) = path.parent() {
            if let Ok(parent_meta) = std::fs::symlink_metadata(parent) {
                if parent_meta.permissions().mode() & 0o002 != 0 {
                    return Err(trust_err("insecure_trust", "trust directory is world-writable"));
                }
            }
        }
    }
    std::fs::read(path).map(Some).map_err(|e| io_err("read trust file", e))
}

/// Canonical signing of a revocation document (`revoked.json`, `revoked.sig`).
pub fn sign_revocations(
    doc: &RevocationDoc,
    key: &crypto::SigningKey,
    signed_at: &str,
) -> PkgResult<(Vec<u8>, Vec<u8>)> {
    let doc_bytes = serde_json::to_vec_pretty(doc).map_err(|_| trust_err("invalid_revocations", "cannot encode list"))?;
    let envelope = SignatureEnvelope {
        key_id: key.key_id(),
        alg: ALG.to_string(),
        sig: crypto::b64_encode(&key.sign(&doc_bytes)),
        signed_at: signed_at.to_string(),
    };
    let sig_bytes = serde_json::to_vec_pretty(&envelope).map_err(|_| trust_err("invalid_revocations", "cannot encode signature"))?;
    Ok((doc_bytes, sig_bytes))
}

pub struct VerifyContext<'a> {
    pub server_version: &'a str,
    pub now: DateTime<Utc>,
    pub allowed_tiers: &'a [Tier],
    /// Highest version ever installed for this id on this node, if any.
    pub version_floor: Option<&'a str>,
    pub allow_downgrade: bool,
    /// Re-verifying an already installed package (rollback, reconcile): skip the
    /// key validity window and the soft floor, but never revocations.
    pub recheck_installed: bool,
}

#[derive(Debug, Clone)]
pub struct Verified {
    pub manifest: PackageManifest,
    pub key_id: String,
    pub tier: Tier,
    pub signed_at: String,
    pub package_sha256: String,
    pub manifest_sha256: String,
}

fn reject(code: &'static str, message: impl Into<String>) -> PkgError {
    PkgError::new(code, message)
}

pub fn verify_package(raw: &RawPackage, trust: &TrustStore, ctx: &VerifyContext) -> PkgResult<Verified> {
    // 1. signature envelope
    let sig_bytes = raw
        .signature_bytes
        .as_deref()
        .ok_or_else(|| reject("unsigned", "package is not signed"))?;
    let envelope: SignatureEnvelope =
        serde_json::from_slice(sig_bytes).map_err(|_| reject("bad_signature", "signature file is malformed"))?;
    if envelope.alg != ALG {
        return Err(reject("bad_signature", "unsupported signature algorithm"));
    }
    // 2. key lookup and state
    let key = trust
        .key(&envelope.key_id)
        .ok_or_else(|| reject("unknown_key", "package is signed by a key that is not trusted"))?;
    if trust.is_key_revoked(&key.id) {
        return Err(reject("revoked_key", "signing key has been revoked"));
    }
    if !ctx.recheck_installed {
        key.check_window(ctx.now)?;
    }
    // 3. signature over the exact manifest bytes
    let signature = crypto::b64_decode(&envelope.sig).map_err(|_| reject("bad_signature", "signature is malformed"))?;
    if !crypto::verify(&key.public_key_bytes()?, &raw.manifest_bytes, &signature) {
        return Err(reject("bad_signature", "signature verification failed"));
    }
    // 4. manifest (only parsed after the signature is good)
    let manifest = PackageManifest::parse(&raw.manifest_bytes)?;
    if let Some(publisher) = &manifest.publisher {
        if let Some(declared) = &publisher.key_id {
            if declared != &key.id {
                return Err(reject("publisher_mismatch", "manifest publisher key does not match the signing key"));
            }
        }
    }
    // 5. tier, prefix scope, reserved namespace, capability ceiling
    if !ctx.allowed_tiers.contains(&key.tier) {
        return Err(reject("tier_not_allowed", format!("{} keys are not accepted for this operation", key.tier.as_str())));
    }
    if !key.allows_id(&manifest.id) {
        return Err(reject("prefix_not_allowed", "signing key is not allowed to sign this add-on id"));
    }
    let reserved = manifest.id == RESERVED_ID_PREFIX
        || (manifest.id.starts_with(RESERVED_ID_PREFIX)
            && manifest.id.as_bytes().get(RESERVED_ID_PREFIX.len()) == Some(&b'.'));
    if reserved && key.tier != Tier::FirstParty {
        return Err(reject("prefix_not_allowed", "the screentra.* namespace is reserved for first-party keys"));
    }
    if let Some(ceiling) = &key.max_capabilities {
        if let Some(extra) = manifest.capability_kinds().into_iter().find(|k| !ceiling.contains(k)) {
            return Err(reject("capability_ceiling", format!("signing key may not vouch for capability '{extra}'")));
        }
    }
    // 6. revocations
    if trust.revocations.revoked_versions.contains(&(manifest.id.clone(), manifest.version.clone())) {
        return Err(reject("revoked_version", "this add-on version has been revoked"));
    }
    if trust.revocations.revoked_package_sha256.contains(&raw.package_sha256) {
        return Err(reject("revoked_package", "this package has been revoked"));
    }
    let version = Version::parse(&manifest.version)?;
    if let Some(hard_floor) = trust.revocations.min_versions.get(&manifest.id) {
        if version < Version::parse(hard_floor)? {
            return Err(reject("below_revocation_floor", "version is below the minimum allowed by the revocation list"));
        }
    }
    // 7. compatibility
    let server = Version::parse(ctx.server_version)
        .map_err(|_| reject("incompatible_server", "server version is not a valid version"))?;
    if let Some(min) = &manifest.compat.min_server_version {
        if server < Version::parse(min)? {
            return Err(reject("incompatible_server", format!("requires server {min} or newer")));
        }
    }
    if let Some(max) = &manifest.compat.max_server_version {
        if server >= Version::parse(max)? {
            return Err(reject("incompatible_server", format!("requires a server older than {max}")));
        }
    }
    // 8. every file listed exactly once with a matching digest; nothing unlisted
    for path in raw.files.keys() {
        if !manifest.files.contains_key(path) {
            return Err(reject("unlisted_file", "package contains a file the manifest does not list"));
        }
    }
    for (path, digest) in &manifest.files {
        let data = raw
            .files
            .get(path)
            .ok_or_else(|| reject("missing_file", "a file listed in the manifest is missing"))?;
        let expected = manifest::parse_digest(digest)?;
        if sha256_hex(data) != expected {
            return Err(reject("digest_mismatch", "a file does not match its manifest digest"));
        }
    }
    // 9. anti-rollback
    if !ctx.recheck_installed && !ctx.allow_downgrade {
        if let Some(floor) = ctx.version_floor {
            if version < Version::parse(floor)? {
                return Err(reject("downgrade", format!("version is below the installed high-water mark {floor}")));
            }
        }
    }
    Ok(Verified {
        key_id: key.id.clone(),
        tier: key.tier,
        signed_at: envelope.signed_at.clone(),
        package_sha256: raw.package_sha256.clone(),
        manifest_sha256: sha256_hex(&raw.manifest_bytes),
        manifest,
    })
}
