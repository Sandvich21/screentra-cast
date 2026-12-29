//! Verifier and trust-store tests, including the malicious-package cases.

use super::builder::{build_signed_package, resign};
use super::container::{encode_package, read_package_bytes, Limits, SignatureEnvelope};
use super::crypto::{self, SigningKey};
use super::manifest::{Capability, PackageManifest};
use super::testkit::*;
use super::trust::*;
use std::collections::BTreeMap;

fn ctx<'a>(tiers: &'a [Tier]) -> VerifyContext<'a> {
    VerifyContext {
        server_version: SERVER,
        now: now(),
        allowed_tiers: tiers,
        version_floor: None,
        allow_downgrade: false,
        recheck_installed: false,
    }
}

fn verify_bytes(bytes: &[u8], trust: &TrustStore, tiers: &[Tier]) -> Result<Verified, String> {
    verify_package(&raw(bytes), trust, &ctx(tiers)).map_err(|e| e.code.to_string())
}

pub(super) fn first_party() -> (SigningKey, TrustStore) {
    let key = key();
    let trust = store_with(vec![trust_key(&key, Tier::FirstParty, &["screentra", "acme"])]);
    (key, trust)
}

pub(super) fn code<T: std::fmt::Debug>(r: Result<T, String>) -> String {
    r.unwrap_err()
}

// ---- verifier -------------------------------------------------------------

#[test]
fn accepts_a_valid_package_and_reports_key_tier_and_digests() {
    let (key, trust) = first_party();
    let bytes = archive("acme.air", "1.0.0", &key);
    let verified = verify_bytes(&bytes, &trust, &Tier::ALL).unwrap();
    assert_eq!(verified.manifest.id, "acme.air");
    assert_eq!(verified.tier, Tier::FirstParty);
    assert_eq!(verified.key_id, key.key_id());
    assert_eq!(verified.package_sha256.len(), 64);
}

#[test]
fn rejects_unsigned_unknown_and_spoofed_signatures() {
    let (key, trust) = first_party();
    let good = raw(&archive("acme.air", "1.0.0", &key));
    let unsigned = encode_package(&good.manifest_bytes, None, &good.files).unwrap();
    assert_eq!(code(verify_bytes(&unsigned, &trust, &Tier::ALL)), "unsigned");
    // Signed by a key nobody trusts.
    let stranger = super::testkit::key();
    assert_eq!(code(verify_bytes(&archive("acme.air", "1.0.0", &stranger), &trust, &Tier::ALL)), "unknown_key");
    // Claims the trusted key id but carries the stranger's signature.
    let forged = SignatureEnvelope {
        key_id: key.key_id(),
        alg: "ed25519".into(),
        sig: crypto::b64_encode(&stranger.sign(&good.manifest_bytes)),
        signed_at: signed_at().into(),
    };
    let bytes = encode_package(&good.manifest_bytes, Some(&serde_json::to_vec(&forged).unwrap()), &good.files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "bad_signature");
    // Unsupported algorithm and garbage signature file.
    let mut alg = forged.clone();
    alg.alg = "rsa".into();
    let bytes = encode_package(&good.manifest_bytes, Some(&serde_json::to_vec(&alg).unwrap()), &good.files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "bad_signature");
    let bytes = encode_package(&good.manifest_bytes, Some(b"nope"), &good.files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "bad_signature");
}

#[test]
fn tampering_with_the_manifest_or_any_file_is_detected() {
    let (key, trust) = first_party();
    let good = raw(&archive("acme.air", "1.0.0", &key));
    let sig = good.signature_bytes.clone().unwrap();
    // Manifest bytes changed after signing.
    let mut tampered = good.manifest_bytes.clone();
    let at = tampered.windows(5).position(|w| w == b"1.0.0").unwrap();
    tampered[at] = b'2';
    let bytes = encode_package(&tampered, Some(&sig), &good.files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "bad_signature");
    // A file replaced: digest mismatch.
    let mut files = good.files.clone();
    files.insert("web/app.js".into(), b"steal();".to_vec());
    let bytes = encode_package(&good.manifest_bytes, Some(&sig), &files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "digest_mismatch");
    // An extra, unlisted file.
    let mut files = good.files.clone();
    files.insert("web/extra.js".into(), b"x".to_vec());
    let bytes = encode_package(&good.manifest_bytes, Some(&sig), &files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "unlisted_file");
    // A listed file removed.
    let mut files = good.files.clone();
    files.remove("web/app.js");
    let bytes = encode_package(&good.manifest_bytes, Some(&sig), &files).unwrap();
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "missing_file");
}

#[test]
fn key_validity_window_is_enforced_but_not_for_rechecks() {
    let key = key();
    let mut expired = trust_key(&key, Tier::FirstParty, &["acme"]);
    expired.not_after = Some("2026-01-01T00:00:00Z".into());
    let bytes = archive("acme.air", "1.0.0", &key);
    assert_eq!(code(verify_bytes(&bytes, &store_with(vec![expired.clone()]), &Tier::ALL)), "key_expired");
    let mut future = trust_key(&key, Tier::FirstParty, &["acme"]);
    future.not_before = Some("2027-01-01T00:00:00Z".into());
    assert_eq!(code(verify_bytes(&bytes, &store_with(vec![future]), &Tier::ALL)), "key_not_yet_valid");
    let mut recheck = ctx(&Tier::ALL);
    recheck.recheck_installed = true;
    assert!(verify_package(&raw(&bytes), &store_with(vec![expired]), &recheck).is_ok());
}

#[test]
fn tier_prefix_reserved_namespace_and_capability_ceiling() {
    let key = key();
    let local = store_with(vec![trust_key(&key, Tier::Local, &["dev"])]);
    // Wrong tier for the operation (e.g. seeding accepts first-party only).
    assert_eq!(code(verify_bytes(&archive("dev.tool", "1.0.0", &key), &local, &[Tier::FirstParty])), "tier_not_allowed");
    assert!(verify_bytes(&archive("dev.tool", "1.0.0", &key), &local, &Tier::ALL).is_ok());
    // Outside the key's id prefixes, including a look-alike prefix without the dot boundary.
    assert_eq!(code(verify_bytes(&archive("other.tool", "1.0.0", &key), &local, &Tier::ALL)), "prefix_not_allowed");
    assert_eq!(code(verify_bytes(&archive("devious.tool", "1.0.0", &key), &local, &Tier::ALL)), "prefix_not_allowed");
    assert!(verify_bytes(&archive("dev", "1.0.0", &key), &local, &Tier::ALL).is_ok());
    // The screentra.* namespace is reserved even for a local key scoped to '*'.
    let wildcard = store_with(vec![trust_key(&key, Tier::Local, &["*"])]);
    assert_eq!(code(verify_bytes(&archive("screentra.weather", "1.0.0", &key), &wildcard, &Tier::ALL)), "prefix_not_allowed");
    assert!(verify_bytes(&archive("screentra-other", "1.0.0", &key), &wildcard, &Tier::ALL).is_ok());
    // A first-party key may use it.
    let first = store_with(vec![trust_key(&key, Tier::FirstParty, &["screentra"])]);
    assert!(verify_bytes(&archive("screentra.weather", "1.0.0", &key), &first, &Tier::ALL).is_ok());
    // Capability ceiling.
    let mut limited = trust_key(&key, Tier::ThirdParty, &["acme"]);
    limited.max_capabilities = Some(vec!["addon_storage".into()]);
    let trust = store_with(vec![limited]);
    let mut template = template("acme.cam", "1.0.0");
    template.capabilities.push(Capability { kind: "camera_capture".into(), params: BTreeMap::new() });
    let bytes = archive_with(template, &files(), &key);
    assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), "capability_ceiling");
}

#[test]
fn third_party_keys_cannot_hold_the_wildcard_prefix() {
    let key = key();
    let bad = trust_key(&key, Tier::ThirdParty, &["*"]);
    assert!(TrustStore::from_keys(vec![bad]).is_err());
}

#[test]
fn first_party_seed_packages_accept_this_server_version() {
    // max_server_version is exclusive. The 0.1.14 release pack failed because the seed still said 0.1.14.
    use super::semver::Version;
    let server = Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["screentra-weather", "screentra-traffic", "screentra-camera", "screentra-esign-bridge", "screentra-hall-pass"] {
        let path = root.join(format!("addon-packages/{name}/package/manifest.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("parse {path:?}: {e}"));
        let max = v["compat"]["max_server_version"].as_str().unwrap_or("");
        assert!(!max.is_empty(), "{name} must set max_server_version (exclusive) so a stale seed cannot ship");
        let max_v = Version::parse(max).unwrap_or_else(|e| panic!("{name} max_server_version {max}: {e}"));
        assert!(
            server < max_v,
            "{name} max_server_version {max} is exclusive and does not accept server {server:?}; bump it"
        );
    }
}

#[test]
fn bundled_first_party_manifests_pass_package_validation() {
    // The v0.1.19 release pack failed on "description is too long" (the e-sign bridge description grew past the
    // 500-character limit) after CI had passed, because only the release workflow packs the seed. Validate here.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["screentra-weather", "screentra-traffic", "screentra-camera", "screentra-esign-bridge", "screentra-hall-pass"] {
        let path = root.join(format!("addon-packages/{name}/package/manifest.json"));
        // Validate exactly what `screentra-addon pack` would produce (as `screentra-addon validate <dir>` does).
        let dir = path.parent().unwrap();
        let (bytes, files) = super::container::collect_directory(dir, &Limits::default())
            .unwrap_or_else(|e| panic!("{name}: cannot collect {dir:?}: {e}"));
        let template: PackageManifest = serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{name}: manifest.json: {e}"));
        let finalized = super::builder::finalize_manifest(template, &files)
            .unwrap_or_else(|e| panic!("{name} manifest does not pass package validation: {e}"));
        PackageManifest::parse(&finalized).unwrap_or_else(|e| panic!("{name} packed manifest does not parse: {e}"));
    }
}

#[test]
fn first_party_seed_packages_cover_a_release_candidate_and_its_final_release() {
    // The crate version is the base version of the release (0.1.21) while release-tag.txt carries the rc suffix
    // (v0.1.21-rc.1). The bundled packages must be accepted by the base version, and max_server_version is exclusive,
    // so the window has to reach past it.
    use super::semver::Version;
    let server = Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version");
    let final_release = Version::parse(&format!("{}.{}.{}", server.major, server.minor, server.patch)).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["screentra-weather", "screentra-traffic", "screentra-camera", "screentra-esign-bridge", "screentra-hall-pass"] {
        let path = root.join(format!("addon-packages/{name}/package/manifest.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let max = Version::parse(v["compat"]["max_server_version"].as_str().unwrap()).unwrap();
        let min = Version::parse(v["compat"]["min_server_version"].as_str().unwrap()).unwrap();
        assert!(min <= server, "{name}: min_server_version above the server");
        assert!(final_release < max, "{name}: max_server_version {max:?} would reject the final {final_release:?} after this release candidate");
        // Seeding replaces an installed copy only with a strictly newer package: rc.1 > the previous final, final > rc.N.
        let pkg = Version::parse(v["version"].as_str().unwrap()).unwrap();
        assert_eq!((pkg.major, pkg.minor, pkg.patch), (server.major, server.minor, server.patch), "{name}: package base version tracks the server");
    }
    let rc = |s: &str| Version::parse(s).unwrap();
    assert!(rc("0.1.20") < rc("0.1.21-rc.1") && rc("0.1.21-rc.1") < rc("0.1.21-rc.2") && rc("0.1.21-rc.2") < rc("0.1.21"));
    assert!(rc("0.1.21") < rc("0.1.22-rc.1") && rc("0.1.22-rc.1") < rc("0.1.22"));
}

#[test]
fn compatibility_uses_real_semver_including_release_candidates() {
    let (key, trust) = first_party();
    let build = |min: Option<&str>, max: Option<&str>| {
        let mut t = template("acme.air", "1.0.0");
        t.compat.min_server_version = min.map(str::to_string);
        t.compat.max_server_version = max.map(str::to_string);
        archive_with(t, &files(), &key)
    };
    let check = |server: &str, bytes: &[u8]| {
        let mut c = ctx(&Tier::ALL);
        c.server_version = server;
        verify_package(&raw(bytes), &trust, &c).map_err(|e| e.code.to_string())
    };
    assert!(check("0.1.10", &build(Some("0.1.9"), None)).is_ok(), "0.1.10 >= 0.1.9 numerically");
    assert_eq!(code(check("0.1.9", &build(Some("0.1.10"), None))), "incompatible_server");
    assert_eq!(code(check("0.1.5-rc.3", &build(Some("0.1.5"), None))), "incompatible_server");
    assert!(check("0.1.5-rc.3", &build(Some("0.1.5-rc.2"), None)).is_ok());
    assert!(check("0.1.5", &build(Some("0.1.5-rc.3"), None)).is_ok());
    assert_eq!(code(check("0.3.0", &build(None, Some("0.3.0")))), "incompatible_server");
    assert!(check("0.3.0-rc.1", &build(None, Some("0.3.0"))).is_ok());
}

#[test]
fn publisher_key_must_match_the_signing_key() {
    let (key, trust) = first_party();
    let mut t = template("acme.air", "1.0.0");
    t.publisher = Some(super::manifest::Publisher { name: "Acme".into(), key_id: Some("ed25519:0000000000000000".into()) });
    assert_eq!(code(verify_bytes(&archive_with(t.clone(), &files(), &key), &trust, &Tier::ALL)), "publisher_mismatch");
    t.publisher.as_mut().unwrap().key_id = Some(key.key_id());
    assert!(verify_bytes(&archive_with(t, &files(), &key), &trust, &Tier::ALL).is_ok());
}

// ---- trust store / revocations -------------------------------------------

pub(super) fn root_key_and_trust() -> (SigningKey, SigningKey, TrustStore) {
    let signer = key();
    let root = key();
    let mut root_entry = trust_key(&root, Tier::FirstParty, &["acme"]);
    root_entry.can_sign_revocations = true;
    let trust = store_with(vec![trust_key(&signer, Tier::FirstParty, &["acme"]), root_entry]);
    (signer, root, trust)
}

pub(super) fn revocation(serial: u64) -> RevocationDoc {
    RevocationDoc {
        format: REVOCATIONS_FORMAT.into(),
        serial,
        issued_at: "2026-12-02T12:00:00Z".into(),
        revoked_key_ids: vec![],
        revoked_versions: vec![],
        revoked_package_sha256: vec![],
        min_versions: BTreeMap::new(),
    }
}

#[test]
fn signed_revocations_block_keys_versions_digests_and_raise_floors() {
    let (signer, root, mut trust) = root_key_and_trust();
    let bytes = archive("acme.air", "1.0.0", &signer);
    let digest = read_package_bytes(&bytes, &Limits::default()).unwrap().package_sha256;
    for (label, mutate, expected) in [
        ("key", Box::new(|d: &mut RevocationDoc, k: &SigningKey, _: &str| d.revoked_key_ids.push(k.key_id())) as Box<dyn Fn(&mut RevocationDoc, &SigningKey, &str)>, "revoked_key"),
        ("version", Box::new(|d, _, _| d.revoked_versions.push(RevokedVersion { id: "acme.air".into(), version: "1.0.0".into() })), "revoked_version"),
        ("digest", Box::new(|d, _, h| d.revoked_package_sha256.push(h.to_string())), "revoked_package"),
        ("floor", Box::new(|d, _, _| { d.min_versions.insert("acme.air".into(), "1.0.1".into()); }), "below_revocation_floor"),
    ] {
        let mut doc = revocation(1);
        mutate(&mut doc, &signer, &digest);
        let (doc_bytes, sig_bytes) = sign_revocations(&doc, &root, signed_at()).unwrap();
        trust.apply_revocations(&doc_bytes, &sig_bytes, now()).unwrap();
        assert_eq!(code(verify_bytes(&bytes, &trust, &Tier::ALL)), expected, "{label}");
    }
    // The hard floor cannot be bypassed with allow_downgrade.
    let mut c = ctx(&Tier::ALL);
    c.allow_downgrade = true;
    assert_eq!(verify_package(&raw(&bytes), &trust, &c).unwrap_err().code, "below_revocation_floor");
}

#[test]
fn revocation_lists_are_authenticated() {
    let (signer, root, mut trust) = root_key_and_trust();
    let (doc, sig) = sign_revocations(&revocation(1), &root, signed_at()).unwrap();
    // Tampered payload.
    let mut tampered = doc.clone();
    let at = tampered.windows(1).position(|w| w == b"1").unwrap();
    tampered[at] = b'2';
    assert!(trust.apply_revocations(&tampered, &sig, now()).is_err());
    // Signed by a trusted key that may not sign revocations.
    let (doc2, sig2) = sign_revocations(&revocation(1), &signer, signed_at()).unwrap();
    assert!(trust.apply_revocations(&doc2, &sig2, now()).is_err());
    // Signed by an unknown key.
    let (doc3, sig3) = sign_revocations(&revocation(1), &key(), signed_at()).unwrap();
    assert!(trust.apply_revocations(&doc3, &sig3, now()).is_err());
    // A list may not revoke its own signer.
    let mut selfish = revocation(1);
    selfish.revoked_key_ids.push(root.key_id());
    let (doc4, sig4) = sign_revocations(&selfish, &root, signed_at()).unwrap();
    assert!(trust.apply_revocations(&doc4, &sig4, now()).is_err());
    // Malformed digest.
    let mut bad_digest = revocation(1);
    bad_digest.revoked_package_sha256.push("XYZ".into());
    let (doc5, sig5) = sign_revocations(&bad_digest, &root, signed_at()).unwrap();
    assert!(trust.apply_revocations(&doc5, &sig5, now()).is_err());
    trust.apply_revocations(&doc, &sig, now()).unwrap();
    assert_eq!(trust.revocations.serial, 1);
}

#[test]
fn trust_directory_loads_keys_legacy_key_and_signed_revocations() {
    let dir = temp_dir("trust");
    let a = key();
    let legacy = key();
    let root = key();
    let mut root_entry = trust_key(&root, Tier::FirstParty, &["acme"]);
    root_entry.can_sign_revocations = true;
    let file = TrustFile { format: TRUST_FORMAT.into(), keys: vec![trust_key(&a, Tier::Local, &["dev"]), root_entry] };
    std::fs::write(dir.join(TRUST_FILE), serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    let legacy_path = dir.join("addon-signing.pub");
    std::fs::write(&legacy_path, crypto::public_key_to_spki_pem(&legacy.public_key())).unwrap();
    let mut doc = revocation(7);
    doc.revoked_key_ids.push(a.key_id());
    let (doc_bytes, sig_bytes) = sign_revocations(&doc, &root, signed_at()).unwrap();
    std::fs::write(dir.join(REVOCATIONS_FILE), doc_bytes).unwrap();
    std::fs::write(dir.join(REVOCATIONS_SIG_FILE), sig_bytes).unwrap();

    let trust = TrustStore::load(&dir, Some(&legacy_path), now()).unwrap();
    assert_eq!(trust.keys().count(), 3);
    let migrated = trust.key(&legacy.key_id()).unwrap();
    assert!(migrated.legacy && migrated.tier == Tier::Local && migrated.allowed_id_prefixes == ["*"]);
    assert!(trust.is_key_revoked(&a.key_id()));
    assert_eq!(trust.revocations.serial, 7);
    // The migrated legacy key is local-tier for every non-reserved id, and never signs the revocation list.
    assert!(!migrated.can_sign_revocations);
    // The same key present in trust.json is not added twice.
    let file2 = TrustFile { format: TRUST_FORMAT.into(), keys: vec![trust_key(&legacy, Tier::Local, &["dev"])] };
    let dir2 = temp_dir("trust2");
    std::fs::write(dir2.join(TRUST_FILE), serde_json::to_vec(&file2).unwrap()).unwrap();
    let again = TrustStore::load(&dir2, Some(&legacy_path), now()).unwrap();
    assert_eq!(again.keys().count(), 1);
    assert_eq!(again.key(&legacy.key_id()).unwrap().tier, Tier::Local);
    // Missing directory and files: empty store.
    assert_eq!(TrustStore::load(&dir.join("nope"), None, now()).unwrap().keys().count(), 0);
}

#[test]
fn migrated_legacy_key_is_local_tier_and_cannot_claim_first_party_powers() {
    let dir = temp_dir("trust-legacy");
    let legacy = key();
    let legacy_path = dir.join("addon-signing.pub");
    std::fs::write(&legacy_path, crypto::public_key_to_spki_pem(&legacy.public_key())).unwrap();
    let mut trust = TrustStore::load(&dir, Some(&legacy_path), now()).unwrap();
    let migrated = trust.key(&legacy.key_id()).unwrap();
    assert_eq!((migrated.tier, migrated.legacy, migrated.can_sign_revocations), (Tier::Local, true, false));
    assert_eq!(migrated.allowed_id_prefixes, ["*"]);
    // Still accepted for ordinary ids (existing signed add-ons keep working) ...
    let ok = verify_bytes(&archive("acme.air", "1.0.0", &legacy), &trust, &Tier::ALL).unwrap();
    assert_eq!(ok.tier, Tier::Local);
    // ... but never in a first-party-only context (seeding, first-party-only installs) ...
    assert_eq!(
        code(verify_bytes(&archive("acme.air", "1.0.0", &legacy), &trust, &[Tier::FirstParty])),
        "tier_not_allowed"
    );
    // ... never for the reserved screentra.* namespace, even though its prefix list is '*' ...
    assert_eq!(code(verify_bytes(&archive("screentra.weather", "1.0.0", &legacy), &trust, &Tier::ALL)), "prefix_not_allowed");
    assert_eq!(code(verify_bytes(&archive("screentra", "1.0.0", &legacy), &trust, &Tier::ALL)), "prefix_not_allowed");
    // ... and it cannot sign a revocation list.
    let (doc, sig) = sign_revocations(&revocation(1), &legacy, signed_at()).unwrap();
    let err = trust.apply_revocations(&doc, &sig, now()).unwrap_err();
    assert_eq!(err.code, "invalid_revocations");
    assert_eq!(trust.revocations.serial, 0);
}

#[test]
fn trust_directory_fails_closed() {
    let dir = temp_dir("trust-bad");
    let root = key();
    let mut entry = trust_key(&root, Tier::FirstParty, &["acme"]);
    entry.can_sign_revocations = true;
    let file = TrustFile { format: TRUST_FORMAT.into(), keys: vec![entry.clone()] };
    std::fs::write(dir.join(TRUST_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    // revoked.json without revoked.sig
    let (doc, sig) = sign_revocations(&revocation(1), &root, signed_at()).unwrap();
    std::fs::write(dir.join(REVOCATIONS_FILE), &doc).unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_err());
    std::fs::write(dir.join(REVOCATIONS_SIG_FILE), &sig).unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_ok());
    // garbage trust.json / wrong format / mismatching key id
    std::fs::write(dir.join(TRUST_FILE), b"{").unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_err());
    let mut wrong_id = entry.clone();
    wrong_id.id = "ed25519:0000000000000000".into();
    let file = TrustFile { format: TRUST_FORMAT.into(), keys: vec![wrong_id] };
    std::fs::write(dir.join(TRUST_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_err());
    let file = TrustFile { format: "other".into(), keys: vec![entry] };
    std::fs::write(dir.join(TRUST_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_err());
}

#[cfg(unix)]
#[test]
fn world_writable_trust_files_are_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("trust-perm");
    let file = TrustFile { format: TRUST_FORMAT.into(), keys: vec![] };
    let path = dir.join(TRUST_FILE);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(TrustStore::load(&dir, None, now()).unwrap_err().code, "insecure_trust");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(TrustStore::load(&dir, None, now()).is_ok());
}

// ---- builder --------------------------------------------------------------

#[test]
fn packing_is_deterministic_and_resigning_replaces_the_signature() {
    let key = key();
    let a = build_signed_package(template("acme.air", "1.0.0"), &files(), &key, signed_at()).unwrap();
    let b = build_signed_package(template("acme.air", "1.0.0"), &files(), &key, signed_at()).unwrap();
    assert_eq!(a, b);
    let other = super::testkit::key();
    let re = resign(&raw(&a), &other, signed_at()).unwrap();
    let trust = store_with(vec![trust_key(&other, Tier::FirstParty, &["acme"])]);
    assert!(verify_bytes(&re, &trust, &Tier::ALL).is_ok());
    let manifest = PackageManifest::parse(&raw(&a).manifest_bytes).unwrap();
    assert_eq!(manifest.files.len(), 2);
    assert_eq!(manifest.signing.unwrap().format, "screentra-pkg-1");
}
