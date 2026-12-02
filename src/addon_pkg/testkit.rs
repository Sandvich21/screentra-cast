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

pub fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("screentra-pkg-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
