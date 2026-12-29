//! Offline seeding: install first-party signed packages bundled with a release
//! on first start, with a pre-approved grant.
//!
//! Design
//! * Release bundles ship `*.scpkg` files in one directory (default
//!   `<install dir>/addon-seed`).  They are ordinary v2 packages: the same
//!   verifier, trust store and revocations apply, no network is needed.
//! * Seeding is controlled by `SCREENTRA_CAST_ADDON_SEED`, **on by default since Phase 3**
//!   (`=0` turns it off; when off it does not even read the directory).
//! * Only keys of tier `first_party` are accepted (a `local` or `third_party` key
//!   cannot seed, whatever the file name).
//! * Idempotent and conservative: an add-on already installed at the same or a newer
//!   version is skipped; an add-on an administrator removed is not re-seeded (the
//!   ledger in `.trust-state.json` remembers it); an older bundle never downgrades.
//! * A seeded add-on gets a `seed` grant for exactly the capabilities in its signed
//!   manifest (plus the audited `providers` approval when it has WASM providers; never
//!   `services`) and is enabled on first install (except the ids in `store::SEED_DISABLED`, such as
//!   the e-sign bridge and hall pass, which an administrator must switch on); an administrator's later choice is
//!   preserved across upgrades.
//! * One bad bundle never blocks the others or server start-up.

use super::container::{read_package, Limits};
use super::store::{InstallKind, InstallOptions, PackageStore};
use super::trust::{Tier, TrustStore};
use super::AuditEvent;
use chrono::{DateTime, Utc};
use std::path::PathBuf;

pub const ENV_ENABLE: &str = "SCREENTRA_CAST_ADDON_SEED";
pub const ENV_DIR: &str = "SCREENTRA_CAST_ADDON_SEED_DIR";
pub const PACKAGE_EXTENSION: &str = "scpkg";
const MAX_SEED_PACKAGES: usize = 64;

#[derive(Debug, Clone)]
pub struct SeedConfig {
    pub enabled: bool,
    pub dir: PathBuf,
}

impl SeedConfig {
    pub fn from_env(default_dir: PathBuf) -> SeedConfig {
        // Phase 3: on by default (the bundled first-party add-ons such as weather replace core features);
        // `SCREENTRA_CAST_ADDON_SEED=0` (or false/no/off) turns it off.
        let enabled = !std::env::var(ENV_ENABLE)
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
            .unwrap_or(false);
        let dir = std::env::var(ENV_DIR).map(PathBuf::from).unwrap_or(default_dir);
        SeedConfig { enabled, dir }
    }
}

#[derive(Debug, Default)]
pub struct SeedReport {
    pub installed: Vec<String>,
    pub skipped: Vec<(String, String)>,
    pub events: Vec<AuditEvent>,
}

pub fn seed(
    store: &PackageStore,
    trust: &TrustStore,
    config: &SeedConfig,
    server_version: &str,
    now: DateTime<Utc>,
) -> SeedReport {
    let mut report = SeedReport::default();
    if !config.enabled {
        return report;
    }
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&config.dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(PACKAGE_EXTENSION))
            .collect(),
        Err(_) => return report,
    };
    files.sort();
    files.truncate(MAX_SEED_PACKAGES);
    let options = InstallOptions {
        server_version,
        now,
        allowed_tiers: &[Tier::FirstParty],
        allow_downgrade: false,
        source: "seed",
        seed: true,
    };
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
        let raw = match read_package(&path, &Limits::default()) {
            Ok(raw) => raw,
            Err(error) => {
                report.events.push(AuditEvent::failure(
                    "addon.install.rejected",
                    "unknown",
                    format!("source=seed code={}", error.code),
                ));
                report.skipped.push((name, error.code.to_string()));
                continue;
            }
        };
        match store.install(&raw, trust, &options) {
            Ok(outcome) => {
                report.events.extend(outcome.events);
                match outcome.kind {
                    InstallKind::Skipped | InstallKind::Unchanged => report.skipped.push((
                        name,
                        outcome.skip_reason.unwrap_or_else(|| "already installed".to_string()),
                    )),
                    _ => report.installed.push(name),
                }
            }
            Err(failure) => {
                report.events.extend(failure.events);
                report.skipped.push((name, failure.error.code.to_string()));
            }
        }
    }
    report
}
