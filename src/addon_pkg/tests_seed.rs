//! Offline seeding.

use super::crypto::SigningKey;
use super::manifest::*;
use super::seed::{seed, SeedConfig};
use super::testkit::*;
use super::tests_trust::{first_party, revocation, root_key_and_trust};
use super::trust::*;
use std::collections::BTreeMap;

// ---- seeding --------------------------------------------------------------

fn seed_setup() -> (SigningKey, TrustStore, TestStore, TempDir) {
    let (key, trust) = first_party();
    (key, trust, new_store_in_temp(), temp_dir("seed"))
}

fn config(enabled: bool, dir: &std::path::Path) -> SeedConfig {
    SeedConfig { enabled, dir: dir.to_path_buf() }
}

#[test]
fn seeding_is_a_no_op_unless_enabled() {
    let (key, trust, store, dir) = seed_setup();
    std::fs::write(dir.join("a.scpkg"), archive("screentra.weather", "1.0.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(false, &dir), SERVER, now());
    assert!(report.installed.is_empty() && report.skipped.is_empty() && report.events.is_empty());
    assert!(store.list().unwrap().is_empty());
    assert!(!store.root().exists(), "nothing is created on disk when seeding is off");
}

#[test]
fn seeding_installs_first_party_packages_with_a_preapproved_grant() {
    let (key, trust, store, dir) = seed_setup();
    let mut weather = template("screentra.weather", "1.0.0");
    weather.capabilities.push(Capability { kind: "network_egress".into(), params: BTreeMap::new() });
    std::fs::write(dir.join("weather.scpkg"), archive_with(weather, &files(), &key)).unwrap();
    std::fs::write(dir.join("notes.txt"), b"ignored").unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert_eq!(report.installed, ["weather.scpkg"]);
    assert_eq!(report.events[0].event_type, "addon.install");
    assert!(report.events[0].detail.contains("source=seed"));
    let state = store.state("screentra.weather").unwrap().unwrap();
    assert!(state.enabled && state.is_active());
    let grant = state.current_record().unwrap().grant.clone().unwrap();
    assert_eq!((grant.source.as_str(), grant.capabilities.clone()), ("seed", vec!["network_egress".to_string()]));
    // Second start: nothing changes.
    let again = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert!(again.installed.is_empty());
    assert_eq!(again.skipped.len(), 1);
    assert!(again.events.is_empty());
}

#[test]
fn the_esign_bridge_is_seeded_granted_but_disabled_and_an_admin_enable_survives_updates() {
    let (key, trust, store, dir) = seed_setup();
    std::fs::write(dir.join("bridge.scpkg"), archive("screentra.esign-bridge", "1.0.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert_eq!(report.installed, ["bridge.scpkg"], "{:?}", report.skipped);
    let state = store.state("screentra.esign-bridge").unwrap().unwrap();
    assert!(!state.enabled && !state.is_active(), "the bridge must never switch itself on");
    assert_eq!(state.current_record().unwrap().grant.as_ref().unwrap().source, "seed", "but it is pre-approved");
    // An administrator turns it on; the next release's seed keeps that choice.
    store.set_enabled("screentra.esign-bridge", true, now()).map_err(|f| f.error).unwrap();
    std::fs::write(dir.join("bridge.scpkg"), archive("screentra.esign-bridge", "1.0.1", &key)).unwrap();
    seed(&store, &trust, &config(true, &dir), SERVER, now());
    let state = store.state("screentra.esign-bridge").unwrap().unwrap();
    assert_eq!(state.current, "1.0.1");
    assert!(state.enabled && state.is_active());
    // Other first-party packages still start enabled.
    std::fs::write(dir.join("weather.scpkg"), archive("screentra.weather", "1.0.0", &key)).unwrap();
    seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert!(store.state("screentra.weather").unwrap().unwrap().enabled);
}

#[test]
fn seeding_rejects_non_first_party_keys_and_bad_files_without_blocking_good_ones() {
    let (key, trust, store, dir) = seed_setup();
    let local = super::testkit::key();
    let mut keys: Vec<_> = trust.keys().cloned().collect();
    keys.push(trust_key(&local, Tier::Local, &["acme"]));
    let trust = TrustStore::from_keys(keys).unwrap();
    std::fs::write(dir.join("a-local.scpkg"), archive("acme.local", "1.0.0", &local)).unwrap();
    std::fs::write(dir.join("b-garbage.scpkg"), b"not an archive").unwrap();
    std::fs::write(dir.join("c-good.scpkg"), archive("acme.good", "1.0.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert_eq!(report.installed, ["c-good.scpkg"]);
    assert_eq!(report.skipped.len(), 2);
    assert!(report.skipped.iter().any(|(n, why)| n == "a-local.scpkg" && why == "tier_not_allowed"));
    assert!(store.state("acme.local").unwrap().is_none());
    assert_eq!(report.events.iter().filter(|e| e.outcome == "failure").count(), 2);
}

#[test]
fn seeding_never_downgrades_never_resurrects_and_keeps_admin_disable() {
    let (key, trust, store, dir) = seed_setup();
    let path = dir.join("w.scpkg");
    std::fs::write(&path, archive("acme.w", "1.1.0", &key)).unwrap();
    seed(&store, &trust, &config(true, &dir), SERVER, now());
    // An older bundle does nothing.
    std::fs::write(&path, archive("acme.w", "1.0.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert!(report.installed.is_empty());
    assert_eq!(store.state("acme.w").unwrap().unwrap().current, "1.1.0");
    // An administrator disables it; a newer bundle upgrades but stays disabled.
    store.set_enabled("acme.w", false, now()).unwrap();
    std::fs::write(&path, archive("acme.w", "1.2.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert_eq!(report.installed.len(), 1);
    let state = store.state("acme.w").unwrap().unwrap();
    assert_eq!(state.current, "1.2.0");
    assert!(!state.enabled);
    // Removed by an administrator: not re-seeded, even by a newer bundle.
    store.remove("acme.w").unwrap();
    std::fs::write(&path, archive("acme.w", "1.3.0", &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert!(report.installed.is_empty());
    assert!(store.state("acme.w").unwrap().is_none());
}

#[test]
fn seeding_respects_revocations() {
    let (signer, root, mut trust) = root_key_and_trust();
    let store = new_store_in_temp();
    let dir = temp_dir("seed-rev");
    std::fs::write(dir.join("a.scpkg"), archive("acme.a", "1.0.0", &signer)).unwrap();
    let mut doc = revocation(1);
    doc.revoked_key_ids.push(signer.key_id());
    let (d, s) = sign_revocations(&doc, &root, signed_at()).unwrap();
    trust.apply_revocations(&d, &s, now()).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), SERVER, now());
    assert!(report.installed.is_empty());
    assert_eq!(report.skipped[0].1, "revoked_key");
}


#[test]
fn checked_in_fixture_package_seeds_with_its_checked_in_trust_store() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/addon-seed");
    // Load exactly what an administrator would put in the trust directory.
    let trust = TrustStore::load(&fixtures, None, now()).unwrap();
    assert_eq!(trust.keys().count(), 1);
    assert_eq!(trust.keys().next().unwrap().tier, Tier::FirstParty);
    let store = new_store_in_temp();
    let report = seed(&store, &trust, &config(true, &fixtures), SERVER, now());
    assert_eq!(report.installed, ["screentra.fixture-clock.scpkg"], "{report:?}");
    let state = store.state("screentra.fixture-clock").unwrap().unwrap();
    assert_eq!(state.current, "1.0.0");
    assert!(state.enabled && state.is_active());
    let grant = state.current_record().unwrap().grant.clone().unwrap();
    assert_eq!((grant.source.as_str(), grant.capabilities), ("seed", vec!["addon_storage".to_string()]));
    let installed = store.version_dir("screentra.fixture-clock", "1.0.0").unwrap();
    assert!(std::fs::read_to_string(installed.join("web/index.html")).unwrap().contains("Fixture clock"));
    // The same package is rejected by an empty trust store, and by seeding when the tier is not first-party.
    let empty = TrustStore::empty();
    let other_store = new_store_in_temp();
    let report = seed(&other_store, &empty, &config(true, &fixtures), SERVER, now());
    assert!(report.installed.is_empty());
    assert_eq!(report.skipped[0].1, "unknown_key");
}

fn new_store_in_temp() -> TestStore {
    TestStore::new("seed-store")
}

#[test]
fn seeding_refuses_a_package_signed_by_the_migrated_legacy_key() {
    let dir = temp_dir("seed-legacy");
    let legacy = key();
    let legacy_path = dir.join("addon-signing.pub");
    std::fs::write(&legacy_path, super::crypto::public_key_to_spki_pem(&legacy.public_key())).unwrap();
    let trust = TrustStore::load(&dir, Some(&legacy_path), now()).unwrap();
    let seed_dir = temp_dir("seed-legacy-pkgs");
    std::fs::write(seed_dir.join("a.scpkg"), archive("acme.air", "1.0.0", &legacy)).unwrap();
    let store = new_store_in_temp();
    let report = seed(&store, &trust, &config(true, &seed_dir), SERVER, now());
    assert!(report.installed.is_empty(), "{report:?}");
    assert_eq!(report.skipped[0].1, "tier_not_allowed");
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn seeding_replaces_an_installed_copy_whose_compat_window_no_longer_covers_the_server() {
    // .25 had weather/traffic/camera installed with max_server_version 0.1.14 (exclusive). The 0.1.16 seed shipped
    // the same version numbers with a wider window, so seeding skipped them ("already installed at the same or a newer
    // version") and the stale copies stayed. A newer seed version must replace them, keep them enabled, and keep
    // the admin's grant source.
    let (key, trust, store, dir) = seed_setup();
    let path = dir.join("screentra.weather.scpkg");
    let mut old = template("screentra.weather", "0.1.14");
    old.compat.min_server_version = Some("0.1.12".into());
    old.compat.max_server_version = Some("0.1.14".into());
    std::fs::write(&path, archive_with(old, &files(), &key)).unwrap();
    let first = seed(&store, &trust, &config(true, &dir), "0.1.13", now());
    assert_eq!(first.installed.len(), 1, "{:?}", first.skipped);

    // Same version, wider window: skipped (this is the bug the version bump fixes).
    let mut same = template("screentra.weather", "0.1.14");
    same.compat.min_server_version = Some("0.1.12".into());
    same.compat.max_server_version = Some("0.1.18".into());
    std::fs::write(&path, archive_with(same, &files(), &key)).unwrap();
    let skipped = seed(&store, &trust, &config(true, &dir), "0.1.17", now());
    assert!(skipped.installed.is_empty());
    assert_eq!(store.state("screentra.weather").unwrap().unwrap().current, "0.1.14");

    // Bumped version: replaces the stale copy on the newer server.
    let mut new = template("screentra.weather", "0.1.17");
    new.compat.min_server_version = Some("0.1.12".into());
    new.compat.max_server_version = Some("0.1.18".into());
    std::fs::write(&path, archive_with(new, &files(), &key)).unwrap();
    let report = seed(&store, &trust, &config(true, &dir), "0.1.17", now());
    assert_eq!(report.installed, ["screentra.weather.scpkg"], "{:?}", report.skipped);
    let state = store.state("screentra.weather").unwrap().unwrap();
    assert_eq!(state.current, "0.1.17");
    assert!(state.enabled && state.is_active());
    assert_eq!(state.current_record().unwrap().grant.as_ref().unwrap().source, "seed");
}

#[test]
fn bundled_first_party_seed_versions_are_at_least_the_server_version() {
    // Seeding only replaces an installed copy with a strictly newer version, so each release that changes a seed
    // package (compat window included) must bump it. Keep the bundled versions in step with the core.
    use super::semver::Version;
    let server = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["screentra-weather", "screentra-traffic", "screentra-camera", "screentra-esign-bridge", "screentra-hall-pass"] {
        let path = root.join(format!("addon-packages/{name}/package/manifest.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let version = Version::parse(v["version"].as_str().unwrap()).unwrap();
        assert!(version >= server, "{name} version {version:?} is older than server {server:?}; bump it with the release");
    }
}
