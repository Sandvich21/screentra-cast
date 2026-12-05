//! Package store: install/update/rollback, retention, downgrade floor, grants, revocations, audit events.

use super::manifest::*;
use super::store::{InstallFailure, InstallKind, InstallOptions, PackageStore};
use super::testkit::*;
use super::tests_trust::{code, first_party, revocation, root_key_and_trust};
use super::trust::*;
use std::collections::BTreeMap;

// ---- package store --------------------------------------------------------

fn opts<'a>(tiers: &'a [Tier]) -> InstallOptions<'a> {
    InstallOptions { server_version: SERVER, now: now(), allowed_tiers: tiers, allow_downgrade: false, source: "upload", seed: false }
}

fn install(store: &PackageStore, trust: &TrustStore, bytes: &[u8]) -> Result<super::store::InstallOutcome, InstallFailure> {
    store.install(&raw(bytes), trust, &opts(&Tier::ALL))
}

fn new_store() -> TestStore {
    TestStore::new("store")
}

#[test]
fn install_update_retains_two_versions_and_rollback_reverifies() {
    let (key, trust) = first_party();
    let store = new_store();
    let first = install(&store, &trust, &archive("acme.air", "1.0.0", &key)).unwrap();
    assert_eq!(first.kind, InstallKind::Install);
    assert_eq!(first.events[0].event_type, "addon.install");
    assert!(!first.state.unwrap().enabled, "uploads are not enabled until approved");
    install(&store, &trust, &archive("acme.air", "1.1.0", &key)).unwrap();
    let third = install(&store, &trust, &archive("acme.air", "1.2.0", &key)).unwrap();
    assert_eq!(third.kind, InstallKind::Update);
    let state = store.state("acme.air").unwrap().unwrap();
    assert_eq!(state.history, ["1.2.0", "1.1.0"]);
    assert!(!store.version_dir("acme.air", "1.0.0").unwrap().exists(), "oldest version pruned");
    assert!(store.version_dir("acme.air", "1.1.0").unwrap().is_dir());
    // Roll back to the retained version; the floor stays at 1.2.0.
    let (state, events) = store.rollback("acme.air", None, &trust, SERVER, now()).unwrap();
    assert_eq!(state.current, "1.1.0");
    assert_eq!(events[0].event_type, "addon.rollback");
    assert_eq!(store.trust_state().unwrap().floors["acme.air"], "1.2.0");
    // Rolling forward works too; a version that is not retained does not.
    assert_eq!(store.rollback("acme.air", Some("1.2.0"), &trust, SERVER, now()).unwrap().0.current, "1.2.0");
    assert_eq!(store.rollback("acme.air", Some("1.0.0"), &trust, SERVER, now()).unwrap_err().error.code, "no_rollback");
}

#[test]
fn rollback_refuses_a_version_revoked_after_it_was_installed() {
    let (signer, root, mut trust) = root_key_and_trust();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "1.0.0", &signer)).unwrap();
    install(&store, &trust, &archive("acme.air", "1.1.0", &signer)).unwrap();
    let mut doc = revocation(1);
    doc.revoked_versions.push(RevokedVersion { id: "acme.air".into(), version: "1.0.0".into() });
    let (d, s) = sign_revocations(&doc, &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    let failure = store.rollback("acme.air", None, &trust, SERVER, now()).unwrap_err();
    assert_eq!(failure.error.code, "revoked_version");
    assert_eq!(failure.events[0].outcome, "failure");
    assert_eq!(store.state("acme.air").unwrap().unwrap().current, "1.1.0");
}

#[test]
fn downgrades_need_an_explicit_flag_and_do_not_lower_the_floor() {
    let (key, trust) = first_party();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "1.1.0", &key)).unwrap();
    let failure = install(&store, &trust, &archive("acme.air", "1.0.0", &key)).unwrap_err();
    assert_eq!(failure.error.code, "downgrade");
    assert_eq!(failure.events[0].event_type, "addon.install.rejected");
    let mut options = opts(&Tier::ALL);
    options.allow_downgrade = true;
    let outcome = store.install(&raw(&archive("acme.air", "1.0.0", &key)), &trust, &options).unwrap();
    assert_eq!(outcome.kind, InstallKind::Downgrade);
    assert_eq!(outcome.events[0].event_type, "addon.downgrade");
    assert_eq!(store.trust_state().unwrap().floors["acme.air"], "1.1.0");
    assert_eq!(store.state("acme.air").unwrap().unwrap().current, "1.0.0");
}

#[test]
fn removal_keeps_the_floor_so_an_old_version_cannot_come_back() {
    let (key, trust) = first_party();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "2.0.0", &key)).unwrap();
    let events = store.remove("acme.air").unwrap();
    assert_eq!(events[0].event_type, "addon.remove");
    assert!(store.state("acme.air").unwrap().is_none());
    assert_eq!(code(install(&store, &trust, &archive("acme.air", "1.0.0", &key)).map_err(|f| f.error.code.to_string())), "downgrade");
    assert!(install(&store, &trust, &archive("acme.air", "2.0.1", &key)).is_ok());
}

#[test]
fn same_version_is_idempotent_but_different_contents_conflict() {
    let (key, trust) = first_party();
    let store = new_store();
    let bytes = archive("acme.air", "1.0.0", &key);
    install(&store, &trust, &bytes).unwrap();
    let again = install(&store, &trust, &bytes).unwrap();
    assert_eq!(again.kind, InstallKind::Unchanged);
    assert!(again.events.is_empty());
    let mut other_files = files();
    other_files.insert("web/index.html".into(), b"different".to_vec());
    let other = archive_with(template("acme.air", "1.0.0"), &other_files, &key);
    assert_eq!(install(&store, &trust, &other).unwrap_err().error.code, "version_conflict");
}

#[test]
fn enable_requires_a_grant_for_high_risk_packages_and_audits() {
    let (key, trust) = first_party();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "1.0.0", &key)).unwrap();
    let (state, events) = store.set_enabled("acme.air", true, now()).unwrap();
    assert!(state.enabled && state.is_active());
    assert_eq!(state.current_record().unwrap().grant.as_ref().unwrap().source, "admin");
    assert_eq!(events[0].event_type, "addon.enable");
    let (state, events) = store.set_enabled("acme.air", false, now()).unwrap();
    assert!(!state.is_active());
    assert_eq!(events[0].event_type, "addon.disable");
    let mut cam = template("acme.cam", "1.0.0");
    cam.capabilities.push(Capability { kind: "camera_capture".into(), params: BTreeMap::new() });
    install(&store, &trust, &archive_with(cam, &files(), &key)).unwrap();
    let failure = store.set_enabled("acme.cam", true, now()).unwrap_err();
    assert_eq!(failure.error.code, "approval_required");
    assert_eq!(failure.events[0].outcome, "failure");
    assert_eq!(store.set_enabled("acme.missing", true, now()).unwrap_err().error.code, "not_found");
}

#[test]
fn first_party_updates_keep_their_grant_only_when_nothing_new_is_requested() {
    let (key, trust) = first_party();
    let store = new_store();
    let mut v1 = template("acme.air", "1.0.0");
    v1.capabilities.push(Capability { kind: "addon_storage".into(), params: BTreeMap::new() });
    install(&store, &trust, &archive_with(v1.clone(), &files(), &key)).unwrap();
    store.set_enabled("acme.air", true, now()).unwrap();
    let mut v11 = v1.clone();
    v11.version = "1.1.0".into();
    install(&store, &trust, &archive_with(v11, &files(), &key)).unwrap();
    let state = store.state("acme.air").unwrap().unwrap();
    assert_eq!(state.current_record().unwrap().grant.as_ref().unwrap().source, "auto_update");
    assert!(state.is_active());
    // A new capability needs approval again.
    let mut v12 = v1.clone();
    v12.version = "1.2.0".into();
    v12.capabilities.push(Capability { kind: "network_egress".into(), params: BTreeMap::new() });
    install(&store, &trust, &archive_with(v12, &files(), &key)).unwrap();
    let state = store.state("acme.air").unwrap().unwrap();
    assert!(state.current_record().unwrap().grant.is_none() && !state.is_active());
    // Third-party keys never auto-grant.
    let other = super::testkit::key();
    let trust2 = store_with(vec![trust_key(&other, Tier::ThirdParty, &["vendor"])]);
    install(&store, &trust2, &archive("vendor.x", "1.0.0", &other)).unwrap();
    store.set_enabled("vendor.x", true, now()).unwrap();
    install(&store, &trust2, &archive("vendor.x", "1.0.1", &other)).unwrap();
    assert!(store.state("vendor.x").unwrap().unwrap().current_record().unwrap().grant.is_none());
}

#[test]
fn reconcile_disables_add_ons_whose_key_or_version_was_revoked() {
    let (signer, root, mut trust) = root_key_and_trust();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "1.0.0", &signer)).unwrap();
    store.set_enabled("acme.air", true, now()).unwrap();
    assert!(store.reconcile_revocations(&trust).unwrap().is_empty());
    let mut doc = revocation(3);
    doc.revoked_key_ids.push(signer.key_id());
    let (d, s) = sign_revocations(&doc, &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    let events = store.reconcile_revocations(&trust).unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.event_type).collect();
    assert_eq!(kinds, ["addon.revoked", "addon.disable"]);
    let state = store.state("acme.air").unwrap().unwrap();
    assert!(!state.enabled && !state.is_active());
    assert_eq!(store.set_enabled("acme.air", true, now()).unwrap_err().error.code, "revoked");
    // Idempotent.
    assert!(store.reconcile_revocations(&trust).unwrap().is_empty());
}

#[test]
fn an_older_revocation_list_is_rejected_after_a_newer_one_was_accepted() {
    let (signer, root, mut trust) = root_key_and_trust();
    let store = new_store();
    let (d, s) = sign_revocations(&revocation(5), &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    install(&store, &trust, &archive("acme.air", "1.0.0", &signer)).unwrap();
    assert_eq!(store.trust_state().unwrap().revocation_serial, 5);
    let (d, s) = sign_revocations(&revocation(2), &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    let failure = install(&store, &trust, &archive("acme.air", "1.0.1", &signer)).unwrap_err();
    assert_eq!(failure.error.code, "revocation_rollback");
    // Deleting the list entirely is also a rollback.
    let (signer2, trust2) = first_party();
    let _ = signer2;
    assert_eq!(store.reconcile_revocations(&trust2).unwrap_err().code, "revocation_rollback");
}

#[test]
fn rejected_installs_are_audited_with_a_reason_code_and_never_write_files() {
    let (key, trust) = first_party();
    let store = new_store();
    let stranger = super::testkit::key();
    let failure = install(&store, &trust, &archive("acme.air", "1.0.0", &stranger)).unwrap_err();
    assert_eq!(failure.error.code, "unknown_key");
    assert_eq!(failure.events.len(), 1);
    assert_eq!(failure.events[0].target, "acme.air");
    assert!(failure.events[0].detail.contains("code=unknown_key"));
    assert!(store.list().unwrap().is_empty());
    assert!(!store.root().join("acme.air").exists());
    let _ = key;
}

#[test]
fn stored_files_are_private_and_match_the_package() {
    let (key, trust) = first_party();
    let store = new_store();
    install(&store, &trust, &archive("acme.air", "1.0.0", &key)).unwrap();
    let dir = store.version_dir("acme.air", "1.0.0").unwrap();
    assert_eq!(std::fs::read(dir.join("web/app.js")).unwrap(), b"console.log('hi');");
    assert!(dir.join("manifest.json").is_file() && dir.join("manifest.sig").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("web/app.js")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
}


fn provider_template(id: &str, version: &str) -> crate::addon_pkg::manifest::PackageManifest {
    serde_json::from_value(serde_json::json!({
        "schema_version": 2, "id": id, "name": "P", "version": version,
        "components": [{ "type": "provider", "id": "quote", "entry": "wasm/p.wasm" }],
        "capabilities": [{ "kind": "widget_provide", "channels": [{ "name": "s", "component": "quote" }] }]
    }))
    .unwrap()
}

fn provider_files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([("wasm/p.wasm".to_string(), b"\0asm\x01\0\0\0".to_vec())])
}

#[test]
fn approvals_are_off_by_default_audited_bound_to_the_grant_and_dropped_on_update() {
    let (key, trust) = first_party();
    let store = new_store();
    install(&store, &trust, &archive_with(provider_template("acme.p", "1.0.0"), &provider_files(), &key)).unwrap();
    let (state, _) = store.set_enabled("acme.p", true, now()).unwrap();
    let grant = state.current_record().unwrap().grant.clone().unwrap();
    assert!(grant.approvals.is_empty() && !grant.has_approval("providers"), "enabling does not approve providers");

    // Refusals: unknown approval, nothing to approve, unknown add-on — all audited as failures.
    for (id, kind, code) in [("acme.p", "everything", "bad_request"), ("acme.p", "services", "not_applicable"), ("acme.none", "providers", "not_found")] {
        let failure = store.set_approval(id, kind, true, "admin1", now()).unwrap_err();
        assert_eq!(failure.error.code, code, "{id} {kind}");
        assert_eq!(failure.events[0].outcome, "failure");
        assert_eq!(failure.events[0].event_type, "addon.approval.grant");
    }
    let (state, events) = store.set_approval("acme.p", "providers", true, "admin1", now()).unwrap();
    assert!(state.current_record().unwrap().grant.as_ref().unwrap().has_approval("providers"));
    assert_eq!(events[0].event_type, "addon.approval.grant");
    assert!(events[0].detail.contains("approval=providers") && events[0].detail.contains("by=admin1") && events[0].detail.contains("changed=true"));
    // Idempotent, and persisted.
    let (_, again) = store.set_approval("acme.p", "providers", true, "admin1", now()).unwrap();
    assert!(again[0].detail.contains("changed=false"));
    assert!(store.state("acme.p").unwrap().unwrap().current_record().unwrap().grant.as_ref().unwrap().has_approval("providers"));

    // Taking it back is audited too.
    let (state, events) = store.set_approval("acme.p", "providers", false, "admin2", now()).unwrap();
    assert!(!state.current_record().unwrap().grant.as_ref().unwrap().has_approval("providers"));
    assert_eq!(events[0].event_type, "addon.approval.revoke");
    assert!(events[0].detail.contains("by=admin2") && events[0].detail.contains("changed=true"));

    // An update (even a first-party one with nothing new) gets a fresh grant WITHOUT the approval.
    store.set_approval("acme.p", "providers", true, "admin1", now()).unwrap();
    install(&store, &trust, &archive_with(provider_template("acme.p", "1.1.0"), &provider_files(), &key)).unwrap();
    let state = store.state("acme.p").unwrap().unwrap();
    let grant = state.current_record().unwrap().grant.clone();
    assert!(grant.as_ref().map_or(true, |g| !g.has_approval("providers")), "approvals never carry over to new code");

    // A revoked version cannot be approved.
    let mut revoked = store.state("acme.p").unwrap().unwrap();
    let current = revoked.current.clone();
    revoked.versions.get_mut(&current).unwrap().revoked = true;
    std::fs::write(store.root().join("acme.p").join("state.json"), serde_json::to_vec(&revoked).unwrap()).unwrap();
    assert_eq!(store.set_approval("acme.p", "providers", true, "admin1", now()).unwrap_err().error.code, "revoked");
}

#[test]
fn approving_services_is_the_execution_approval_for_a_high_risk_package() {
    let (key, trust) = first_party();
    let store = new_store();
    let manifest: crate::addon_pkg::manifest::PackageManifest = serde_json::from_value(serde_json::json!({
        "schema_version": 2, "id": "acme.svc", "name": "S", "version": "1.0.0",
        "components": [{ "type": "service", "id": "ingest", "exec": ["bin/ingest"] }]
    }))
    .unwrap();
    let files = BTreeMap::from([("bin/ingest".to_string(), b"#!/bin/sh\n".to_vec())]);
    install(&store, &trust, &archive_with(manifest, &files, &key)).unwrap();
    assert_eq!(store.set_enabled("acme.svc", true, now()).unwrap_err().error.code, "approval_required");
    let (state, _) = store.set_approval("acme.svc", "services", true, "admin1", now()).unwrap();
    assert_eq!(state.current_record().unwrap().grant.as_ref().unwrap().granted_by, "admin1");
    let (state, _) = store.set_enabled("acme.svc", true, now()).unwrap();
    assert!(state.is_active());
}

#[test]
fn seeding_a_re_signed_copy_of_the_installed_version_is_skipped_not_a_conflict() {
    // 0.1.12-rc.2: release builds re-sign the bundled packages; an unchanged add-on (same manifest and files, new
    // signature envelope) must not fail seeding on servers that already have it.
    let (key, trust) = first_party();
    let store = new_store();
    let first = crate::addon_pkg::builder::build_signed_package(template("acme.air", "1.0.0"), &files(), &key, signed_at()).unwrap();
    let resigned = crate::addon_pkg::builder::build_signed_package(template("acme.air", "1.0.0"), &files(), &key, "2026-12-01T12:00:00Z").unwrap();
    assert_ne!(first, resigned);
    install(&store, &trust, &first).unwrap();
    let tiers = Tier::ALL;
    let seed = InstallOptions { seed: true, source: "seed", ..opts(&tiers) };
    let out = store.install(&raw(&resigned), &trust, &seed).unwrap();
    assert_eq!(out.kind, InstallKind::Skipped);
    // Seeding already skips any version at or below the installed one (so the re-signed rc.2 seed packages are
    // safe on rc.1 servers); a direct upload of different contents under the same version still conflicts.
    let mut other_files = files();
    other_files.insert("web/index.html".into(), b"different".to_vec());
    let other = crate::addon_pkg::builder::build_signed_package(template("acme.air", "1.0.0"), &other_files, &key, signed_at()).unwrap();
    assert_eq!(install(&store, &trust, &other).unwrap_err().error.code, "version_conflict");
}
