//! Shared helpers for the add-on package tests (compiled only for tests).

use super::builder::build_signed_package;
use super::container::{read_package_bytes, Limits, RawPackage};
use super::crypto::SigningKey;
use super::manifest::PackageManifest;
use super::trust::{Tier, TrustStore, TrustedKey};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::BTreeMap;

pub const SERVER: &str = "0.1.10";

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0).unwrap()
}

pub fn signed_at() -> &'static str {
    "2026-12-02T12:00:00Z"
}

pub fn template(id: &str, version: &str) -> PackageManifest {
    serde_json::from_value(serde_json::json!({
        "schema_version": 2, "id": id, "name": "Test add-on", "version": version,
        "description": "fixture", "compat": { "min_server_version": "0.1.4" }
    }))
    .unwrap()
}

pub fn files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        ("web/index.html".to_string(), b"<html>hello</html>".to_vec()),
        ("web/app.js".to_string(), b"console.log('hi');".to_vec()),
    ])
}

pub fn key() -> SigningKey {
    SigningKey::generate().unwrap().0
}

pub fn trust_key(key: &SigningKey, tier: Tier, prefixes: &[&str]) -> TrustedKey {
    TrustedKey::from_public_key("test key", tier, &key.public_key(), prefixes)
}

pub fn store_with(keys: Vec<TrustedKey>) -> TrustStore {
    TrustStore::from_keys(keys).unwrap()
}

pub fn archive(id: &str, version: &str, key: &SigningKey) -> Vec<u8> {
    build_signed_package(template(id, version), &files(), key, signed_at()).unwrap()
}

pub fn archive_with(template: PackageManifest, files: &BTreeMap<String, Vec<u8>>, key: &SigningKey) -> Vec<u8> {
    build_signed_package(template, files, key, signed_at()).unwrap()
}

pub fn raw(bytes: &[u8]) -> RawPackage {
    read_package_bytes(bytes, &Limits::default()).unwrap()
}

/// A uniquely named directory under the system temp dir that is removed when
/// the guard is dropped (including when the test panics).  Holds only
/// `screentra-pkg-*` directories created by this process.
pub struct TempDir(std::path::PathBuf);

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Best effort; a test may have tightened permissions inside.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn temp_dir(label: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("screentra-pkg-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

/// A package store whose backing directory is removed when it is dropped.
pub struct TestStore {
    store: super::store::PackageStore,
    _dir: TempDir,
}

impl TestStore {
    pub fn new(label: &str) -> TestStore {
        let dir = temp_dir(label);
        let store = super::store::PackageStore::new(dir.join("addons-v2"));
        TestStore { store, _dir: dir }
    }
}

impl std::ops::Deref for TestStore {
    type Target = super::store::PackageStore;
    fn deref(&self) -> &super::store::PackageStore {
        &self.store
    }
}
