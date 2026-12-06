//! Add-on package format v2, trust store v2, package store and offline seeding.
//!
//! Phase 1 of the add-on revamp (see `docs/ADDON_REVAMP.md`).  This module tree
//! is deliberately self-contained (std, serde, sha2, ring, base64, flate2, tar,
//! chrono only) so the `screentra-addon` command-line tool can compile the very
//! same verifier the server uses via `#[path]`.  Nothing here executes add-on
//! code, and nothing here is reachable from the v1 declarative / signed-client
//! install path: v1 manifests and `openssl`-verified v1 packages are unchanged.
#![allow(dead_code)]

pub mod builder;
pub mod channels;
pub mod cli;
pub mod container;
pub mod crypto;
pub mod manifest;
pub mod seed;
pub mod semver;
pub mod service;
pub mod store;
pub mod trust;

#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests_seed;
#[cfg(test)]
mod tests_store;
#[cfg(test)]
mod tests_trust;

use std::fmt;

/// An audit record produced by a state-changing package operation.  The server
/// persists these through its normal audit log; the CLI prints them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub event_type: &'static str,
    pub target: String,
    pub outcome: &'static str,
    pub detail: String,
}

impl AuditEvent {
    pub fn success(event_type: &'static str, target: &str, detail: String) -> Self {
        Self { event_type, target: target.to_string(), outcome: "success", detail }
    }
    pub fn failure(event_type: &'static str, target: &str, detail: String) -> Self {
        Self { event_type, target: target.to_string(), outcome: "failure", detail }
    }
}

/// Error with a stable machine-readable `code` (used in audit details and tests)
/// and a message that never contains file contents or key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgError {
    pub code: &'static str,
    pub message: String,
}

impl PkgError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl fmt::Display for PkgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PkgError {}

pub type PkgResult<T> = Result<T, PkgError>;

pub fn io_err(context: &str, error: std::io::Error) -> PkgError {
    PkgError::new("io", format!("{context}: {error}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}
